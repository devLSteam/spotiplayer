-- The devices of a user reach each other over a channel of Realtime that only
-- this user can join. What they say is encrypted with keys that they agreed on
-- with a code, and that never come here.
create policy "own desk hears" on realtime.messages for select to authenticated
  using (extension = 'broadcast'
    and (select realtime.topic()) = 'desk:' || (select auth.uid())::text);
create policy "own desk speaks" on realtime.messages for insert to authenticated
  with check (extension = 'broadcast'
    and (select realtime.topic()) = 'desk:' || (select auth.uid())::text);

-- Addresses and keys are no longer kept here.
update public.devices set desk = null where desk is not null;
