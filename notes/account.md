# The account

An account of spotiplayer has nothing to do with the one at Spotify. It keeps what the
app knows the same on all devices of a user. It is optional, and nothing of that is sent
before somebody signs in. What the app counts for everybody is in `usage.md`.

Supabase stores it. `supabase/migrations/` has the tables. Users can only read their own
rows, and all changes go through functions. `core/src/cloud.rs` is the client,
`gui/src/cloud/` decides what is synced.

## What is synced

| Save | |
|---|---|
| `settings` | Without what belongs to the device: folder, volume, frame rate, cache, delay, Wi-Fi only |
| `blocked`, `mix`, `tempo`, `dramas`, `history` | Never played, mixes, tempos and orders, places in audio dramas, recently played, episodes and searches |
| `diary/<device>/<n>` | What was heard on one device, 56 days each. Only that device writes it |
| `diary/before/<n>` | The history from Spotify and restored backups |

Notes and chats with friends are stored apart from this, see `notes.md` and `social.md`.

Not synced: sign-ins, music, downloads, the cache and the queue.

## How

Each device remembers the last state it had in common with the account. From that, its
own state and the one of the account it makes the new one, so changes of both count and
nothing that was removed comes back (`merge.rs`). Every save has a version. A device that
is not up to date gets no new version and tries again with the newer data (`sync.rs`).
Diaries are added up.

It syncs at the start, 15 seconds after a change (statistics: 10 minutes), every 10
minutes and when the app is closed. The first change of a day keeps a copy of how it was
before, for 14 days.

## Devices that work for each other

With "Control from my other devices" a computer takes orders (`gui/src/cloud/orders.rs`).
The switch belongs to the device and is off at first. Only then does the account know the
name of the computer.

- Downloads: other devices put them into the table `orders`. The computer asks for them once
  a minute and downloads with its own settings, pauses and limits. What was not finished when
  the app was closed starts again with it.
- The DJ desk: both devices join the channel `desk:<user>` of Supabase Realtime
  (`core/src/realtime.rs`), from any network. Policies on `realtime.messages` only let the
  user in. Moves are put together, so that at most about 20 messages a second are sent, and
  nothing at all while nobody is at the desk, except for the heartbeat of the connection.

### Pairing

Whoever gets into the account must not get to the player, so `core/src/remote.rs` pairs two
devices once:

1. The phone asks, and the computer shows six digits for two minutes.
2. Both agree on a key with SPAKE2. Listening does not help to guess the code, and each code
   can be tried once. After five codes nobody can pair for ten minutes.
3. Both prove that they have the key and keep it in `partners.json`, which never leaves the
   device. "Forget paired devices" or signing out removes it.

Each connection has its own keys, made from that one and a random part of both sides.
Everything is encrypted with ChaCha20-Poly1305 and counted, so nothing works twice. The
server only sees which devices talk to each other, and when.

## Setting up the server

- Sign-in with Google, GitHub and others: turn them on under *Authentication > Sign In /
  Providers*. The app shows those that are on. Their callback is
  `https://<project>.supabase.co/auth/v1/callback`.
- *Authentication > URL Configuration*: allow `http://127.0.0.1:8899/**` for the app, and
  the address of `tools/metrics.html` if it is used with these providers.
- Sign-in with a password: *Email* on, *Confirm email* off. The app only offers it then, as
  the mailer of Supabase just writes to members of the project.

## Passwords

No e-mails are sent, so nobody checks the addresses, and a forgotten password needs the
recovery code. It is shown once when the account is made, works once, and only its hash is
stored. An address has either a password or other services, never both: otherwise somebody
could make an account for the address of another person and share it with them later
(`keep_ways_apart`).

## Numbers

`tools/metrics.html` shows sums: accounts, devices, systems, versions, and what
`usage.md` describes. It works for users
in the table `developers`:

```sql
insert into developers select id from auth.users where email = '...';
```
