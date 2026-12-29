-- Computers that let the other devices of their user work them: how to reach
-- them, and what they are to download.

-- Only there while the user wants it. The desk says where the computer listens
-- in its own network, and has the key for it.
alter table public.devices
  add column name text check (length(name) between 1 and 60),
  add column desk jsonb check (octet_length(desk::text) <= 1000);

create table public.orders (
  id uuid primary key default gen_random_uuid(),
  user_id uuid not null,
  device text not null,
  uri text not null check (uri ~ '^spotify:(track|album|playlist|artist|episode|show):[A-Za-z0-9]{22}$'),
  title text not null check (length(title) <= 200),
  state text not null default 'new' check (state in ('new', 'taken', 'done', 'failed')),
  made_at timestamptz not null default now(),
  changed_at timestamptz not null default now(),
  foreign key (user_id, device) references public.devices (user_id, id) on delete cascade
);
create index orders_of_device on public.orders (user_id, device, made_at);

alter table public.orders enable row level security;
revoke all on public.orders from anon, authenticated;
grant select on public.orders to authenticated;
create policy "own orders" on public.orders for select to authenticated
  using (user_id = (select auth.uid()));

-- Lets the others work this device, or no longer if there is no name.
create function public.offer(device text, name text, desk jsonb)
returns void
language plpgsql security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  update public.devices d
    set name = offer.name, desk = case when offer.name is null then null else offer.desk end
    where d.user_id = me and d.id = offer.device;
  if not found then
    raise exception 'unknown device' using errcode = 'P0002';
  end if;
  if offer.name is null then
    delete from public.orders o where o.user_id = me and o.device = offer.device;
  end if;
end;
$$;

create function public.send_order(device text, uri text, title text)
returns void
language plpgsql security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  perform pg_advisory_xact_lock(hashtextextended(me::text, 1));
  if not exists (select 1 from public.devices d
      where d.user_id = me and d.id = send_order.device and d.name is not null) then
    raise exception 'this device takes no orders' using errcode = 'P0002';
  end if;
  delete from public.orders o where o.user_id = me and o.made_at < now() - interval '30 days';
  -- Twice the same is once.
  if exists (select 1 from public.orders o where o.user_id = me and o.device = send_order.device
      and o.uri = send_order.uri and o.state in ('new', 'taken')) then
    return;
  end if;
  if (select count(*) from public.orders o where o.user_id = me) >= 300 then
    delete from public.orders o where o.user_id = me and o.state in ('done', 'failed');
  end if;
  if (select count(*) from public.orders o where o.user_id = me) >= 300 then
    raise exception 'too many orders' using errcode = '54000';
  end if;
  insert into public.orders (user_id, device, uri, title)
    values (me, send_order.device, send_order.uri, left(send_order.title, 200));
end;
$$;

-- Everything that is not over, also what was taken before the app was closed.
create function public.take_orders(device text)
returns table (id uuid, uri text, title text)
language plpgsql security definer set search_path = ''
as $$
#variable_conflict use_column
declare
  me uuid := auth.uid();
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  update public.devices d set seen_at = now() where d.user_id = me and d.id = take_orders.device;
  update public.orders o set state = 'taken', changed_at = now()
    where o.user_id = me and o.device = take_orders.device and o.state = 'new';
  return query select o.id, o.uri, o.title from public.orders o
    where o.user_id = me and o.device = take_orders.device and o.state = 'taken'
    order by o.made_at;
end;
$$;

create function public.finish_order(id uuid, done boolean)
returns void
language plpgsql security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  update public.orders o
    set state = case when finish_order.done then 'done' else 'failed' end, changed_at = now()
    where o.id = finish_order.id and o.user_id = me and o.state = 'taken';
end;
$$;

revoke execute on function public.offer(text, text, jsonb), public.send_order(text, text, text),
  public.take_orders(text), public.finish_order(uuid, boolean) from public, anon;
grant execute on function public.offer(text, text, jsonb), public.send_order(text, text, text),
  public.take_orders(text), public.finish_order(uuid, boolean) to authenticated;
