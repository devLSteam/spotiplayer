-- Accounts of spotiplayer: what is the same on all devices of a user, copies
-- of it from earlier days, and numbers for the developers.
--
-- Users only read their own rows. All changes go through the functions below,
-- which check who asks and how much it is.

create table public.saves (
  user_id uuid not null references auth.users (id) on delete cascade,
  name text not null check (name ~ '^[a-z]+(/[a-z0-9-]{1,40}){0,2}$'),
  data jsonb not null,
  version bigint not null default 1,
  changed_at timestamptz not null default now(),
  primary key (user_id, name)
);

-- What a save was at the beginning of a day.
create table public.copies (
  user_id uuid not null references auth.users (id) on delete cascade,
  day date not null,
  name text not null,
  -- Null if there was none yet.
  data jsonb,
  primary key (user_id, day, name)
);

create table public.devices (
  user_id uuid not null references auth.users (id) on delete cascade,
  id text not null check (id ~ '^[a-z0-9-]{1,40}$'),
  system text not null check (system in ('android', 'windows', 'linux', 'other')),
  app text not null check (length(app) <= 20),
  added_at timestamptz not null default now(),
  seen_at timestamptz not null default now(),
  primary key (user_id, id)
);
create index devices_seen_at on public.devices (seen_at);

-- Who may see the numbers. Only filled by hand.
create table public.developers (
  user_id uuid primary key references auth.users (id) on delete cascade
);

alter table public.saves enable row level security;
alter table public.copies enable row level security;
alter table public.devices enable row level security;
alter table public.developers enable row level security;

revoke all on public.saves, public.copies, public.devices, public.developers from anon, authenticated;
grant select on public.saves, public.copies, public.devices to authenticated;

create policy "own saves" on public.saves for select to authenticated
  using (user_id = (select auth.uid()));
create policy "own copies" on public.copies for select to authenticated
  using (user_id = (select auth.uid()));
create policy "own devices" on public.devices for select to authenticated
  using (user_id = (select auth.uid()));

-- The first question of a device: what is there, and which version of it.
create function public.look(device text, system text, app text)
returns table (name text, version bigint)
language plpgsql security definer set search_path = ''
as $$
#variable_conflict use_column
declare
  me uuid := auth.uid();
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  if not exists (select 1 from public.devices d where d.user_id = me and d.id = look.device)
     and (select count(*) from public.devices d where d.user_id = me) >= 30 then
    raise exception 'too many devices' using errcode = '54000';
  end if;
  insert into public.devices as d (user_id, id, system, app)
    values (me, look.device, look.system, look.app)
    on conflict (user_id, id) do update
      set system = excluded.system, app = excluded.app, seen_at = now();
  return query select s.name, s.version from public.saves s where s.user_id = me;
end;
$$;

-- Stores something that was made from the version `base`, 0 for something new.
-- Returns the new version, or null if another device was faster.
create function public.keep(name text, data jsonb, base bigint)
returns bigint
language plpgsql security definer set search_path = ''
as $$
#variable_conflict use_column
declare
  me uuid := auth.uid();
  old public.saves;
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  if octet_length(keep.data::text) > 2000000 then
    raise exception 'too large' using errcode = '54000';
  end if;
  -- One change of an account at a time.
  perform pg_advisory_xact_lock(hashtextextended(me::text, 0));
  select * into old from public.saves s where s.user_id = me and s.name = keep.name;
  if coalesce(old.version, 0) <> keep.base then
    return null;
  end if;
  if old.version is null
     and (select count(*) from public.saves s where s.user_id = me) >= 500 then
    raise exception 'too many saves' using errcode = '54000';
  end if;
  -- The diaries only grow, so they need no copies.
  if keep.name not like 'diary/%' then
    insert into public.copies (user_id, day, name, data)
      values (me, current_date, keep.name, old.data)
      on conflict do nothing;
    delete from public.copies c where c.user_id = me and c.day < current_date - 14;
  end if;
  insert into public.saves as s (user_id, name, data)
    values (me, keep.name, keep.data)
    on conflict (user_id, name) do update
      set data = excluded.data, version = s.version + 1, changed_at = now();
  return keep.base + 1;
end;
$$;

-- The days one can go back to.
create function public.copied_days()
returns setof date
language sql stable security invoker set search_path = ''
as $$
  select distinct c.day from public.copies c
  where c.user_id = (select auth.uid()) order by c.day desc;
$$;

-- Makes everything as it was at the beginning of that day. The devices take it
-- over with their next look.
create function public.go_back(day date)
returns void
language plpgsql security definer set search_path = ''
as $$
#variable_conflict use_column
declare
  me uuid := auth.uid();
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  perform pg_advisory_xact_lock(hashtextextended(me::text, 0));
  -- So one can also go back to before this.
  insert into public.copies (user_id, day, name, data)
    select me, current_date, s.name, s.data from public.saves s
    where s.user_id = me and s.name not like 'diary/%'
    on conflict do nothing;
  -- The oldest copy since then is what it was on that day.
  update public.saves s
    set data = c.data, version = s.version + 1, changed_at = now()
    from (
      select distinct on (c.name) c.name, c.data from public.copies c
      where c.user_id = me and c.day >= go_back.day
      order by c.name, c.day
    ) c
    where s.user_id = me and s.name = c.name and c.data is not null
      and s.data is distinct from c.data;
end;
$$;

-- Deletes the account and all that belongs to it.
create function public.delete_account()
returns void
language plpgsql security definer set search_path = ''
as $$
begin
  if auth.uid() is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  delete from auth.users where id = auth.uid();
end;
$$;

-- Numbers for the developers. Only sums, nothing about anybody.
create function public.metrics()
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
begin
  if not exists (select 1 from public.developers d where d.user_id = auth.uid()) then
    raise exception 'only for developers' using errcode = '42501';
  end if;
  return jsonb_build_object(
    'accounts', (select count(*) from auth.users),
    'devices', (select count(*) from public.devices),
    'active_day', (select count(distinct user_id) from public.devices where seen_at > now() - interval '1 day'),
    'active_week', (select count(distinct user_id) from public.devices where seen_at > now() - interval '7 days'),
    'active_month', (select count(distinct user_id) from public.devices where seen_at > now() - interval '30 days'),
    'bytes', (select coalesce(sum(pg_column_size(data)), 0) from public.saves)
      + (select coalesce(sum(pg_column_size(data)), 0) from public.copies),
    'database_bytes', pg_database_size(current_database()),
    'systems', (select coalesce(jsonb_object_agg(system, n), '{}') from
      (select system, count(*) n from public.devices group by 1) x),
    'versions', (select coalesce(jsonb_object_agg(app, n), '{}') from
      (select app, count(*) n from public.devices group by 1) x),
    'providers', (select coalesce(jsonb_object_agg(provider, n), '{}') from
      (select provider, count(distinct user_id) n from auth.identities group by 1) x),
    'per_account', (select coalesce(jsonb_object_agg(devices, n), '{}') from
      (select devices, count(*) n from
        (select count(*) devices from public.devices group by user_id) y group by 1) x),
    'days', (select jsonb_agg(jsonb_build_object(
        'day', d.day::date,
        'accounts', (select count(*) from auth.users u where u.created_at::date = d.day::date),
        'devices', (select count(*) from public.devices v where v.added_at::date = d.day::date)
      ) order by d.day)
      from generate_series(current_date - 59, current_date, interval '1 day') d(day))
  );
end;
$$;

revoke execute on all functions in schema public from public, anon;
grant execute on function
  public.look(text, text, text), public.keep(text, jsonb, bigint), public.copied_days(),
  public.go_back(date), public.delete_account(), public.metrics()
  to authenticated;
