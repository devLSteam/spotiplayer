-- Where the app failed. Like the reports of its use, without saying whose.

create table public.crashes (
  id bigint generated always as identity primary key,
  day date not null default current_date,
  system text not null check (system in ('android', 'windows', 'linux', 'other')),
  app text not null check (app ~ '^[0-9a-z.+-]{1,20}$'),
  -- The whole app ended, not only something in the background.
  fatal boolean not null,
  -- The line in the source code.
  place text not null check (place ~ '^[A-Za-z0-9_./+-]{1,160}:[0-9]{1,6}$'),
  reason text not null check (length(reason) <= 200)
);
create index crashes_day on public.crashes (day);

alter table public.crashes enable row level security;
revoke all on public.crashes from anon, authenticated;

create function public.report_crash(
  system text, app text, fatal boolean, place text, reason text)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
#variable_conflict use_column
begin
  -- Anybody can call this, so it must not fill the database.
  if (select count(*) from public.crashes c where c.day = current_date) >= 5000 then
    raise exception 'too many reports' using errcode = '54000';
  end if;
  insert into public.crashes (system, app, fatal, place, reason)
    values (report_crash.system, report_crash.app, report_crash.fatal, report_crash.place,
      report_crash.reason);
  delete from public.crashes c where c.day < current_date - 100;
end;
$$;

-- The most frequent ones of 30 days, for the developers.
create function public.crash_metrics()
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
begin
  if not exists (select 1 from public.developers d where d.user_id = auth.uid()) then
    raise exception 'only for developers' using errcode = '42501';
  end if;
  return jsonb_build_object(
    'days', (select jsonb_agg(jsonb_build_object(
        'day', d.day::date,
        'crashes', (select count(*) from public.crashes c where c.day = d.day::date)
      ) order by d.day)
      from generate_series(current_date - 59, current_date, interval '1 day') d(day)),
    'top', (select coalesce(jsonb_agg(to_jsonb(x) order by x.n desc, x.last desc), '[]') from (
      select c.place, c.reason, c.app, c.fatal, count(*) n, max(c.day) as last,
        string_agg(distinct c.system, ', ') as systems
      from public.crashes c where c.day > current_date - 30
      group by c.place, c.reason, c.app, c.fatal
      order by n desc, last desc limit 50) x)
  );
end;
$$;

revoke execute on function
  public.report_crash(text, text, boolean, text, text), public.crash_metrics()
  from public, anon, authenticated;
grant execute on function public.report_crash(text, text, boolean, text, text)
  to anon, authenticated;
grant execute on function public.crash_metrics() to authenticated;
