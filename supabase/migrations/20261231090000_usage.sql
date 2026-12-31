-- How many use the app, with or without an account, and what they use of it.
--
-- A report has no name or number of the device. It says how many days ago the
-- one before it was. So each device can be counted once in any span of days:
-- by its first report there, which is the one whose predecessor is older.

create table public.usage (
  id bigint generated always as identity primary key,
  -- Not the time, as nobody needs it.
  day date not null default current_date,
  system text not null check (system in ('android', 'windows', 'linux', 'other')),
  app text not null check (app ~ '^[0-9a-z.+-]{1,20}$'),
  source text not null check (source in ('spotify', 'youtube', 'none')),
  account boolean not null,
  -- Days since the last report, null for the first one.
  gap smallint check (gap between 1 and 400),
  -- What was used since then, each with the days since it was reported before.
  features jsonb not null check (jsonb_typeof(features) = 'object')
);
create index usage_day on public.usage (day);

-- First reports. Stays when the reports are deleted.
create table public.installs (
  day date not null default current_date,
  system text not null,
  -- Not there before this version of the app, so really new.
  fresh boolean not null,
  n bigint not null default 1,
  primary key (day, system, fresh)
);

alter table public.usage enable row level security;
alter table public.installs enable row level security;
revoke all on public.usage, public.installs from anon, authenticated;

create function public.report(
  system text, app text, source text, account boolean, fresh boolean, gap int, features jsonb)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
#variable_conflict use_column
begin
  if jsonb_typeof(report.features) is distinct from 'object' then
    raise exception 'unreadable' using errcode = '22023';
  end if;
  if (select count(*) from jsonb_object_keys(report.features)) > 60 or exists (
    select 1 from jsonb_each(report.features) f
    where f.key !~ '^[a-z_]{1,20}$'
      or not (f.value = 'null'::jsonb or f.value::text ~ '^([1-9][0-9]?|[1-3][0-9]{2}|400)$')
  ) then
    raise exception 'unreadable' using errcode = '22023';
  end if;
  -- Anybody can call this, so it must not fill the database.
  if (select count(*) from public.usage u where u.day = current_date) >= 20000 then
    raise exception 'too many reports' using errcode = '54000';
  end if;
  insert into public.usage (system, app, source, account, gap, features)
    values (report.system, report.app, report.source, report.account, report.gap, report.features);
  if report.gap is null then
    insert into public.installs as i (system, fresh)
      values (report.system, coalesce(report.fresh, false))
      on conflict (day, system, fresh) do update set n = i.n + 1;
  end if;
  delete from public.usage u where u.day < current_date - 100;
end;
$$;

-- Numbers for the developers, beside those of `metrics`.
create function public.usage_metrics()
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
begin
  if not exists (select 1 from public.developers d where d.user_id = auth.uid()) then
    raise exception 'only for developers' using errcode = '42501';
  end if;
  return (
    with month as (
      select * from public.usage u
      where u.day > current_date - 30 and (u.gap is null or u.day - u.gap <= current_date - 30)
    ), week as (
      select * from public.usage u
      where u.day > current_date - 7 and (u.gap is null or u.day - u.gap <= current_date - 7)
    )
    select jsonb_build_object(
      'installs', (select coalesce(sum(n), 0) from public.installs),
      'fresh', (select coalesce(sum(n), 0) from public.installs where fresh),
      'active_day', (select count(*) from public.usage where day = current_date),
      'active_week', (select count(*) from week),
      'active_month', (select count(*) from month),
      'systems', (select coalesce(jsonb_object_agg(system, n), '{}') from
        (select system, count(*) n from month group by 1) x),
      'sources', (select coalesce(jsonb_object_agg(source, n), '{}') from
        (select source, count(*) n from month group by 1) x),
      'accounts', (select coalesce(jsonb_object_agg(account, n), '{}') from
        (select account, count(*) n from month group by 1) x),
      -- Of a week, as they change often.
      'versions', (select coalesce(jsonb_object_agg(app, n), '{}') from
        (select app, count(*) n from week group by 1) x),
      'features', (select coalesce(jsonb_object_agg(key, n), '{}') from
        (select f.key, count(*) n
          from public.usage u, jsonb_each_text(u.features) f
          where u.day > current_date - 30
            and (f.value is null or u.day - f.value::int <= current_date - 30)
          group by 1) x),
      'days', (select jsonb_agg(jsonb_build_object(
          'day', d.day::date,
          'active', (select count(*) from public.usage u where u.day = d.day::date),
          'installs', (select coalesce(sum(n), 0) from public.installs i where i.day = d.day::date)
        ) order by d.day)
        from generate_series(current_date - 59, current_date, interval '1 day') d(day))
    )
  );
end;
$$;

revoke execute on function
  public.report(text, text, text, boolean, boolean, int, jsonb), public.usage_metrics()
  from public, anon, authenticated;
grant execute on function public.report(text, text, text, boolean, boolean, int, jsonb)
  to anon, authenticated;
grant execute on function public.usage_metrics() to authenticated;
