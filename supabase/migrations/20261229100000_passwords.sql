-- Accounts with a password. No e-mails are sent, so addresses are not checked
-- and a forgotten password needs the recovery code.

create table public.recovery (
  user_id uuid primary key references auth.users (id) on delete cascade,
  -- SHA-256. The code is random and long, so nobody can guess it.
  code bytea not null
);
alter table public.recovery enable row level security;
revoke all on public.recovery from anon, authenticated;

-- How a code is stored, however it was typed.
create function public.recovery_hash(code text)
returns bytea
language sql immutable set search_path = ''
as $$
  select sha256(convert_to(
    regexp_replace(translate(upper(code), 'OIL', '011'), '[^0-9A-Z]', '', 'g'), 'UTF8'));
$$;

-- Makes a new recovery code, which replaces the old one.
create function public.new_recovery_code()
returns text
language plpgsql volatile security definer set search_path = ''
as $$
declare
  me uuid := auth.uid();
  letters constant text := '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
  random bytea := extensions.gen_random_bytes(20);
  made text := '';
begin
  if not exists (select 1 from auth.identities i where i.user_id = me and i.provider = 'email') then
    raise exception 'this account has no password' using errcode = '42501';
  end if;
  for i in 0..19 loop
    if i > 0 and i % 5 = 0 then
      made := made || '-';
    end if;
    made := made || substr(letters, (get_byte(random, i) & 31) + 1, 1);
  end loop;
  insert into public.recovery as r (user_id, code) values (me, public.recovery_hash(made))
    on conflict (user_id) do update set code = excluded.code;
  return made;
end;
$$;

-- Sets another password. The code works once, and all devices are signed out.
create function public.recover(email text, code text, password text)
returns void
language plpgsql volatile security definer set search_path = ''
as $$
declare
  found_user uuid;
begin
  if octet_length(recover.password) not between 8 and 72 then
    raise exception 'The password needs 8 to 72 characters' using errcode = '22023';
  end if;
  delete from public.recovery r using auth.users u
    where u.id = r.user_id and u.email = lower(trim(recover.email))
      and r.code = public.recovery_hash(recover.code)
    returning r.user_id into found_user;
  if found_user is null then
    raise exception 'The address or the recovery code is wrong' using errcode = '28000';
  end if;
  update auth.users
    set encrypted_password = extensions.crypt(recover.password, extensions.gen_salt('bf', 10)),
      updated_at = now()
    where id = found_user;
  delete from auth.sessions where user_id = found_user;
end;
$$;

-- Nobody checked the address of an account with a password. Without this,
-- somebody could make one for the address of another person and would share
-- the account once that person signs in with GitLab.
create function public.keep_ways_apart()
returns trigger
language plpgsql security definer set search_path = ''
as $$
begin
  if exists (
    select 1 from auth.identities i
    where i.user_id = new.user_id and (i.provider = 'email') <> (new.provider = 'email')
  ) then
    raise exception 'this address already has an account' using errcode = '23505';
  end if;
  return new;
end;
$$;
create trigger keep_ways_apart before insert on auth.identities
  for each row execute function public.keep_ways_apart();

revoke execute on function
  public.recovery_hash(text), public.new_recovery_code(),
  public.recover(text, text, text), public.keep_ways_apart()
  from public, anon, authenticated;
grant execute on function public.new_recovery_code() to authenticated;
grant execute on function public.recover(text, text, text) to anon, authenticated;
