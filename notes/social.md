# Chats and what else friends do

Builds on [notes](notes.md), which says who the friends are and how somebody proves who they
are. `gui/src/social.rs` and `gui/ui/social.slint` are the app, `core/src/social.rs` is the
client, `supabase/migrations/20261231120000_social.sql` has the tables and functions.

## Chats

- A message is a text, a song with or without a text, a reaction to what somebody hears, a
  comment on a moment of a song, or an invite to a Jam.
- Friends can write at once. Everybody else sends a request, which is one message, and has to
  wait until it is accepted or answered. Following somebody accepts their request. The server
  does not store whom somebody follows; whoever looks at their chats says it.
- Only the two of them get messages, but they are not encrypted end to end: whoever runs the
  Supabase project can read them. They are deleted after 90 days, as somebody looks at chats.
- Deleting a chat deletes it for both. Blocking hides both from each other, also their notes.
  Whoever is blocked is not told. They are listed below the friends to write to, to undo it.
  Reporting stores the last 20 messages of the other one in `reports`, which only the
  developers can read, and blocks them.
- There is no push message. The app looks every 30 seconds while it runs, and every 4 seconds
  while a chat is open.

## Comments on moments

They show up as the song gets to the place. The app gets all of them at once, so the server
does not learn which song is playing.

## Song of the day

One for each day (UTC). Friends see it once they have shared their own.

## This week

Only for those who take part: minutes since Monday and up to 50 favourite artists of the last
4 weeks, from the diary of the app. So what is heard in a private session does not count. The
app compares the artists itself. Not taking part any more deletes them at the server.
