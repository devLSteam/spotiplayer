-- Notes: a line and a song that friends see for a day, as with a sticky note.
--
-- Friends are who one follows at Spotify. The server does not know them: a
-- note comes with the names of those who may see it, which are gone with it,
-- and who looks says whom they follow, which is not stored. So both have to
-- follow each other. What counts is that nobody can pose as somebody else,
-- see `link_spotify`.

create table public.people (
  user_id uuid primary key references auth.users (id) on delete cascade,
  -- The name of the account at Spotify, as in `spotify:user:<name>`.
  spotify text not null unique check (length(spotify) between 1 and 100),
  linked_at timestamptz not null default now()
);

create table public.notes (
  id uuid primary key default gen_random_uuid(),
  -- One for each.
  user_id uuid not null unique references public.people (user_id) on delete cascade,
  text text not null check (length(text) <= 60),
  track text check (track ~ '^spotify:track:[A-Za-z0-9]{22}$'),
  -- Where the song starts for friends.
  start_ms int not null default 0 check (start_ms between 0 and 86400000),
  -- Friends who are mentioned.
  tags text[] not null default '{}' check (cardinality(tags) <= 10),
  -- Who may see it.
  audience text[] not null check (cardinality(audience) <= 5000),
  made_at timestamptz not null default now(),
  until timestamptz not null default now() + interval '24 hours',
  check (text <> '' or track is not null)
);
create index notes_until on public.notes (until);

-- What friends answer. Only who wrote the note sees it.
create table public.note_answers (
  note_id uuid not null references public.notes (id) on delete cascade,
  user_id uuid not null references public.people (user_id) on delete cascade,
  heart boolean not null default false,
  text text not null default '' check (length(text) <= 100),
  changed_at timestamptz not null default now(),
  primary key (note_id, user_id)
);
create index note_answers_user on public.note_answers (user_id);

-- Nobody reads or writes them directly, only with the functions below.
alter table public.people enable row level security;
alter table public.notes enable row level security;
alter table public.note_answers enable row level security;
revoke all on public.people, public.notes, public.note_answers from anon, authenticated;

-- Only for the function `link-spotify`, which has asked Spotify who it is.
-- Who proves it last has the name.
create function public.link_spotify(account uuid, spotify text)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
begin
  perform pg_advisory_xact_lock(hashtextextended('link:' || link_spotify.spotify, 0));
  if exists (select 1 from public.people p
      where p.user_id = link_spotify.account and p.spotify = link_spotify.spotify) then
    return;
  end if;
  -- With the notes, as they belong to somebody else now.
  delete from public.people p
    where p.user_id = link_spotify.account or p.spotify = link_spotify.spotify;
  insert into public.people (user_id, spotify)
    values (link_spotify.account, link_spotify.spotify);
end;
$$;

create function public.unlink_spotify()
returns void
language plpgsql volatile security definer set search_path = ''
as $$
begin
  if auth.uid() is null then
    raise exception 'not signed in' using errcode = '42501';
  end if;
  delete from public.people p where p.user_id = auth.uid();
end;
$$;

-- Replaces the note before, with all answers to it.
create function public.post_note(
  text text, track text, start_ms int, tags text[], audience text[])
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
begin
  if not exists (select 1 from public.people p where p.user_id = me) then
    raise exception 'connect Spotify first' using errcode = '42501';
  end if;
  if exists (select 1 from unnest(post_note.audience) a where a is null or length(a) > 100)
     or not (post_note.tags <@ post_note.audience) then
    raise exception 'unreadable' using errcode = '22023';
  end if;
  perform pg_advisory_xact_lock(hashtextextended(me::text, 2));
  delete from public.notes n where n.user_id = me or n.until < now();
  insert into public.notes (user_id, text, track, start_ms, tags, audience)
    values (me, trim(post_note.text), post_note.track, post_note.start_ms,
      post_note.tags, post_note.audience);
end;
$$;

create function public.remove_note()
returns void
language plpgsql volatile security definer set search_path = ''
as $$
begin
  delete from public.notes n where n.user_id = auth.uid() or n.until < now();
end;
$$;

-- A heart, a few words or both. Neither takes the answer back.
create function public.answer_note(note uuid, heart boolean, text text)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
begin
  if not exists (
    select 1 from public.notes n join public.people p on p.user_id = me
    where n.id = answer_note.note and n.until > now() and n.user_id <> me
      and p.spotify = any (n.audience)
  ) then
    raise exception 'this note is gone' using errcode = 'P0002';
  end if;
  if not answer_note.heart and trim(answer_note.text) = '' then
    delete from public.note_answers a where a.note_id = answer_note.note and a.user_id = me;
    return;
  end if;
  insert into public.note_answers as a (note_id, user_id, heart, text)
    values (answer_note.note, me, answer_note.heart, trim(answer_note.text))
    on conflict (note_id, user_id) do update
      set heart = excluded.heart, text = excluded.text, changed_at = now();
end;
$$;

-- The own name, the notes of those one follows, the own one, and the answers
-- to that. Every app asks for this now and then, so old notes do not stay.
create function public.see_notes(follows text[])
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
        and (n.user_id = me or (name = any (n.audience) and p.spotify = any (see_notes.follows)))),
    'answers', (
      select coalesce(jsonb_agg(jsonb_build_object(
        'by', p.spotify, 'heart', a.heart, 'text', a.text) order by a.changed_at desc), '[]')
      from public.note_answers a
      join public.notes n on n.id = a.note_id
      join public.people p on p.user_id = a.user_id
      where n.user_id = me and n.until > now())
  );
end;
$$;

revoke execute on function public.link_spotify(uuid, text), public.unlink_spotify(),
  public.post_note(text, text, int, text[], text[]), public.remove_note(),
  public.answer_note(uuid, boolean, text), public.see_notes(text[])
  from public, anon, authenticated;
grant execute on function public.link_spotify(uuid, text) to service_role;
grant execute on function public.unlink_spotify(),
  public.post_note(text, text, int, text[], text[]), public.remove_note(),
  public.answer_note(uuid, boolean, text), public.see_notes(text[])
  to authenticated;
