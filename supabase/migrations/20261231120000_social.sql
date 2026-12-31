-- What friends do with each other beside notes: chats, a song of the day, and
-- how much and what they listen to.
--
-- Everybody here has proved who they are at Spotify, see `notes`. Whom
-- somebody follows is still not stored. Whoever looks at their chats says it,
-- and requests of those they follow are accepted by that. So friends can write
-- at once, and everybody else has to be let in.

-- Neither of both hears from the other any more.
create table public.blocks (
  user_id uuid not null references public.people (user_id) on delete cascade,
  other uuid not null references public.people (user_id) on delete cascade,
  made_at timestamptz not null default now(),
  primary key (user_id, other)
);
create index blocks_other on public.blocks (other);

create table public.chats (
  id uuid primary key default gen_random_uuid(),
  -- Always in this order, so that two people have one chat.
  a uuid not null references public.people (user_id) on delete cascade,
  b uuid not null references public.people (user_id) on delete cascade,
  asked_by uuid not null,
  accepted boolean not null default false,
  a_read bigint not null default 0,
  b_read bigint not null default 0,
  changed_at timestamptz not null default now(),
  unique (a, b),
  check (a < b)
);
create index chats_b on public.chats (b);

create table public.messages (
  id bigint generated always as identity primary key,
  chat_id uuid not null references public.chats (id) on delete cascade,
  by uuid not null references public.people (user_id) on delete cascade,
  -- A reaction is to what the other one hears. A moment shows up when the
  -- song gets to `at_ms`.
  kind text not null check (kind in ('text', 'song', 'reaction', 'moment', 'jam')),
  text text not null default '' check (length(text) <= 1000),
  track text check (track ~ '^spotify:track:[A-Za-z0-9]{22}$'),
  at_ms int not null default 0 check (at_ms between 0 and 86400000),
  made_at timestamptz not null default now(),
  check (case kind
    when 'text' then text <> '' and track is null
    when 'song' then track is not null
    when 'reaction' then track is not null and length(text) between 1 and 16
    when 'moment' then track is not null and text <> ''
    when 'jam' then text ~ '^https://[a-z.]*spotify\.(com|link)/[^\s]+$' and track is null
  end)
);
create index messages_of_chat on public.messages (chat_id, id desc);
create index messages_made_at on public.messages (made_at);
create index messages_by on public.messages (by, made_at);

-- What was reported, as it was then. Only the developers read it, by hand.
create table public.reports (
  id bigint generated always as identity primary key,
  by uuid references auth.users (id) on delete set null,
  about uuid references auth.users (id) on delete cascade,
  messages jsonb not null,
  made_at timestamptz not null default now()
);
create index reports_by on public.reports (by);
create index reports_about on public.reports (about);

-- One song for each day. Friends see it once they have shared their own.
create table public.day_songs (
  user_id uuid not null references public.people (user_id) on delete cascade,
  day date not null default current_date,
  track text not null check (track ~ '^spotify:track:[A-Za-z0-9]{22}$'),
  audience text[] not null check (cardinality(audience) <= 5000),
  made_at timestamptz not null default now(),
  primary key (user_id, day)
);
create index day_songs_day on public.day_songs (day);

-- What the match and the ranking are made of. Only there while the user wants
-- it, and only for those who share theirs, too.
create table public.tastes (
  user_id uuid primary key references public.people (user_id) on delete cascade,
  -- The Monday of the week that `minutes` is about.
  week date not null,
  minutes int not null check (minutes between 0 and 10080),
  -- The favourites, the best first: [{"uri": …, "name": …}].
  artists jsonb not null check (jsonb_typeof(artists) = 'array'
    and jsonb_array_length(artists) <= 50 and octet_length(artists::text) <= 10000),
  audience text[] not null check (cardinality(audience) <= 5000),
  changed_at timestamptz not null default now()
);

alter table public.blocks enable row level security;
alter table public.chats enable row level security;
alter table public.messages enable row level security;
alter table public.reports enable row level security;
alter table public.day_songs enable row level security;
alter table public.tastes enable row level security;
revoke all on public.blocks, public.chats, public.messages, public.reports,
  public.day_songs, public.tastes from anon, authenticated;

-- Who asks, if they have proved who they are.
create function public.me_there()
returns uuid
language plpgsql stable security definer set search_path = ''
as $$
begin
  if not exists (select 1 from public.people p where p.user_id = auth.uid()) then
    raise exception 'connect Spotify first' using errcode = '42501';
  end if;
  return auth.uid();
end;
$$;

create function public.is_blocked(one uuid, two uuid)
returns boolean
language sql stable security definer set search_path = ''
as $$
  select exists (select 1 from public.blocks k
    where (k.user_id = one and k.other = two) or (k.user_id = two and k.other = one));
$$;

-- Writes to somebody, by their name at Spotify. The first message to somebody
-- who has not accepted is a request, and there is only that one.
create function public.send_message(
  recipient text, kind text, text text, track text, at_ms int)
returns bigint
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
  other uuid;
  chat public.chats;
  made bigint;
begin
  select p.user_id into other from public.people p where p.spotify = send_message.recipient;
  -- Whoever is blocked does not learn that.
  if other is null or other = me or public.is_blocked(me, other) then
    raise exception 'they cannot be reached here' using errcode = 'P0002';
  end if;
  perform pg_advisory_xact_lock(hashtextextended(me::text, 3));
  if (select count(*) from public.messages m
      where m.by = me and m.made_at > now() - interval '1 minute') >= 30 then
    raise exception 'too many messages, wait a moment' using errcode = '54000';
  end if;
  insert into public.chats as c (a, b, asked_by)
    values (least(me, other), greatest(me, other), me)
    on conflict (a, b) do update set changed_at = now()
    returning * into chat;
  if not chat.accepted then
    if chat.asked_by <> me then
      -- An answer lets the other one in.
      update public.chats c set accepted = true where c.id = chat.id;
    elsif exists (select 1 from public.messages m where m.chat_id = chat.id) then
      raise exception 'they have to accept your request first' using errcode = '42501';
    elsif (select count(*) from public.chats c where c.asked_by = me and not c.accepted) > 20 then
      raise exception 'too many open requests' using errcode = '54000';
    end if;
  end if;
  insert into public.messages (chat_id, by, kind, text, track, at_ms)
    values (chat.id, me, send_message.kind, trim(send_message.text), send_message.track,
      send_message.at_ms)
    returning id into made;
  update public.chats c
    set a_read = case when c.a = me then made else c.a_read end,
      b_read = case when c.b = me then made else c.b_read end
    where c.id = chat.id;
  return made;
end;
$$;

-- All chats, the latest first, each with its last message. Those whom the user
-- follows are let in.
create function public.see_chats(follows text[])
returns jsonb
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  delete from public.messages m where m.made_at < now() - interval '90 days';
  update public.chats c set accepted = true
    from public.people p
    where not c.accepted and c.asked_by <> me and me in (c.a, c.b)
      and p.user_id = c.asked_by and p.spotify = any (see_chats.follows);
  return (
    select coalesce(jsonb_agg(jsonb_build_object(
      'id', c.id, 'with', p.spotify, 'accepted', c.accepted, 'asked', c.asked_by = me,
      'read', case when c.a = me then c.b_read else c.a_read end,
      'unread', (select count(*) from public.messages u where u.chat_id = c.id and u.by <> me
        and u.id > case when c.a = me then c.a_read else c.b_read end),
      'last', jsonb_build_object('id', m.id, 'mine', m.by = me, 'kind', m.kind, 'text', m.text,
        'track', m.track, 'at_ms', m.at_ms, 'made_at', extract(epoch from m.made_at)::bigint)
    ) order by m.id desc), '[]')
    from public.chats c
    join public.people p on p.user_id = case when c.a = me then c.b else c.a end
    join lateral (select * from public.messages l where l.chat_id = c.id
      order by l.id desc limit 1) m on true
    where me in (c.a, c.b) and not public.is_blocked(c.a, c.b));
end;
$$;

-- Messages of a chat, the oldest first: the last ones, or those before one.
create function public.see_messages(chat uuid, before bigint)
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  if not exists (select 1 from public.chats c where c.id = see_messages.chat and me in (c.a, c.b)
      and not public.is_blocked(c.a, c.b)) then
    raise exception 'this chat is gone' using errcode = 'P0002';
  end if;
  return (
    select coalesce(jsonb_agg(jsonb_build_object(
      'id', m.id, 'mine', m.by = me, 'kind', m.kind, 'text', m.text, 'track', m.track,
      'at_ms', m.at_ms, 'made_at', extract(epoch from m.made_at)::bigint) order by m.id), '[]')
    from (select * from public.messages l where l.chat_id = see_messages.chat
      and (see_messages.before is null or l.id < see_messages.before)
      order by l.id desc limit 50) m);
end;
$$;

-- Up to this message.
create function public.read_chat(chat uuid, upto bigint)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  update public.chats c
    set a_read = case when c.a = me then greatest(c.a_read, read_chat.upto) else c.a_read end,
      b_read = case when c.b = me then greatest(c.b_read, read_chat.upto) else c.b_read end
    where c.id = read_chat.chat and me in (c.a, c.b)
      and exists (select 1 from public.messages m
        where m.chat_id = c.id and m.id = read_chat.upto);
end;
$$;

create function public.accept_chat(chat uuid)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  update public.chats c set accepted = true
    where c.id = accept_chat.chat and me in (c.a, c.b) and c.asked_by <> me;
end;
$$;

-- For both. Somebody who was not accepted cannot ask again by that, only the
-- one who was asked can delete a request.
create function public.delete_chat(chat uuid)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  delete from public.chats c where c.id = delete_chat.chat and me in (c.a, c.b)
    and (c.accepted or c.asked_by <> me);
end;
$$;

-- What friends said about places in songs. All of it, so that nobody has to
-- tell which song they play.
create function public.see_moments()
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  return (
    select coalesce(jsonb_agg(jsonb_build_object('by', p.spotify, 'text', m.text,
      'track', m.track, 'at_ms', m.at_ms)), '[]')
    from (select l.* from public.messages l join public.chats c on c.id = l.chat_id
      where me in (c.a, c.b) and c.accepted and l.by <> me and l.kind = 'moment'
        and not public.is_blocked(c.a, c.b)
      order by l.id desc limit 500) m
    join public.people p on p.user_id = m.by);
end;
$$;

-- Not a request, or somebody could ask again and again.
create function public.delete_message(message bigint)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  delete from public.messages m using public.chats c
    where m.id = delete_message.message and m.by = me and c.id = m.chat_id and c.accepted;
end;
$$;

create function public.set_blocked(name text, blocked boolean)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
  them uuid;
begin
  select p.user_id into them from public.people p where p.spotify = set_blocked.name;
  if them is null or them = me then
    return;
  end if;
  if set_blocked.blocked then
    insert into public.blocks (user_id, other) values (me, them) on conflict do nothing;
  else
    delete from public.blocks k where k.user_id = me and k.other = them;
  end if;
end;
$$;

create function public.see_blocked()
returns setof text
language sql stable security definer set search_path = ''
as $$
  select p.spotify from public.blocks k join public.people p on p.user_id = k.other
  where k.user_id = auth.uid() order by k.made_at desc;
$$;

-- Keeps the last messages of the other one for the developers, and blocks them.
create function public.report_chat(chat uuid)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
  them uuid;
begin
  select case when c.a = me then c.b else c.a end into them from public.chats c
    where c.id = report_chat.chat and me in (c.a, c.b);
  if them is null then
    raise exception 'this chat is gone' using errcode = 'P0002';
  end if;
  insert into public.reports (by, about, messages)
    select me, them, coalesce(jsonb_agg(jsonb_build_object('kind', m.kind, 'text', m.text,
      'track', m.track, 'made_at', m.made_at) order by m.id), '[]')
    from (select * from public.messages l where l.chat_id = report_chat.chat and l.by = them
      order by l.id desc limit 20) m;
  insert into public.blocks (user_id, other) values (me, them) on conflict do nothing;
end;
$$;

create function public.share_day_song(track text, audience text[])
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  delete from public.day_songs d where d.day < current_date - 1;
  insert into public.day_songs as d (user_id, track, audience)
    values (me, share_day_song.track, share_day_song.audience)
    on conflict (user_id, day) do update
      set track = excluded.track, audience = excluded.audience, made_at = now();
end;
$$;

-- How many friends have shared one today, and which once the user has, too.
create function public.see_day_songs(follows text[])
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
  name text;
  own text;
  found jsonb;
begin
  select p.spotify into name from public.people p where p.user_id = me;
  select d.track into own from public.day_songs d where d.user_id = me and d.day = current_date;
  select coalesce(jsonb_agg(jsonb_build_object('by', p.spotify, 'track', d.track)
      order by d.made_at desc), '[]') into found
    from public.day_songs d join public.people p on p.user_id = d.user_id
    where d.day = current_date and d.user_id <> me and name = any (d.audience)
      and p.spotify = any (see_day_songs.follows) and not public.is_blocked(me, d.user_id);
  return jsonb_build_object('own', own, 'count', jsonb_array_length(found),
    'songs', case when own is null then '[]'::jsonb else found end);
end;
$$;

create function public.share_taste(week date, minutes int, artists jsonb, audience text[])
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
begin
  if share_taste.week not between current_date - 8 and current_date + 1 then
    raise exception 'unreadable' using errcode = '22023';
  end if;
  insert into public.tastes as t (user_id, week, minutes, artists, audience)
    values (me, share_taste.week, share_taste.minutes, share_taste.artists, share_taste.audience)
    on conflict (user_id) do update set week = excluded.week, minutes = excluded.minutes,
      artists = excluded.artists, audience = excluded.audience, changed_at = now();
end;
$$;

create function public.hide_taste()
returns void
language sql volatile security definer set search_path = ''
as $$
  delete from public.tastes t where t.user_id = auth.uid();
$$;

-- Of friends who share theirs, if the user does.
create function public.see_tastes(follows text[])
returns jsonb
language plpgsql stable security definer set search_path = ''
as $$
declare
  me uuid := public.me_there();
  name text;
begin
  if not exists (select 1 from public.tastes t where t.user_id = me) then
    return '[]';
  end if;
  select p.spotify into name from public.people p where p.user_id = me;
  return (
    select coalesce(jsonb_agg(jsonb_build_object('by', p.spotify, 'week', t.week,
      'minutes', t.minutes, 'artists', t.artists)), '[]')
    from public.tastes t join public.people p on p.user_id = t.user_id
    where t.user_id <> me and name = any (t.audience) and p.spotify = any (see_tastes.follows)
      and t.changed_at > now() - interval '30 days' and not public.is_blocked(me, t.user_id));
end;
$$;

-- As before, but without those who are blocked.
create or replace function public.see_notes(follows text[])
returns jsonb
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
  name text;
begin
  if me is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  delete from public.notes n where n.until < now();
  select p.spotify into name from public.people p where p.user_id = me;
  if name is null then
    return jsonb_build_object('me', null, 'notes', '[]'::jsonb, 'answers', '[]'::jsonb);
  end if;
  return jsonb_build_object(
    'me', name,
    'notes', (
      select coalesce(jsonb_agg(jsonb_build_object(
        'id', n.id, 'by', p.spotify, 'text', n.text, 'track', n.track, 'start_ms', n.start_ms,
        'tags', to_jsonb(n.tags), 'made_at', extract(epoch from n.made_at)::bigint,
        'until', extract(epoch from n.until)::bigint,
        'heart', coalesce(a.heart, false), 'answer', coalesce(a.text, '')
      ) order by n.made_at desc), '[]')
      from public.notes n
      join public.people p on p.user_id = n.user_id
      left join public.note_answers a on a.note_id = n.id and a.user_id = me
      where n.until > now()
        and (n.user_id = me or (name = any (n.audience) and p.spotify = any (see_notes.follows)
          and not public.is_blocked(me, n.user_id)))),
    'answers', (
      select coalesce(jsonb_agg(jsonb_build_object(
        'by', p.spotify, 'heart', a.heart, 'text', a.text) order by a.changed_at desc), '[]')
      from public.note_answers a
      join public.notes n on n.id = a.note_id
      join public.people p on p.user_id = a.user_id
      where n.user_id = me and n.until > now() and not public.is_blocked(me, a.user_id))
  );
end;
$$;

revoke execute on function public.me_there(), public.is_blocked(uuid, uuid),
  public.send_message(text, text, text, text, int), public.see_chats(text[]),
  public.see_messages(uuid, bigint), public.see_moments(),
  public.read_chat(uuid, bigint), public.accept_chat(uuid),
  public.delete_chat(uuid), public.delete_message(bigint), public.set_blocked(text, boolean),
  public.see_blocked(), public.report_chat(uuid), public.share_day_song(text, text[]),
  public.see_day_songs(text[]), public.share_taste(date, int, jsonb, text[]),
  public.hide_taste(), public.see_tastes(text[])
  from public, anon, authenticated;
grant execute on function
  public.send_message(text, text, text, text, int), public.see_chats(text[]),
  public.see_messages(uuid, bigint), public.see_moments(),
  public.read_chat(uuid, bigint), public.accept_chat(uuid),
  public.delete_chat(uuid), public.delete_message(bigint), public.set_blocked(text, boolean),
  public.see_blocked(), public.report_chat(uuid), public.share_day_song(text, text[]),
  public.see_day_songs(text[]), public.share_taste(date, int, jsonb, text[]),
  public.hide_taste(), public.see_tastes(text[])
  to authenticated;
