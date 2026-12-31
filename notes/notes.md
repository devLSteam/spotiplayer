# Notes

A line of up to 60 letters, a song or both, which friends see for 24 hours above the
picture in the menu at the left. Everybody has one at a time. It needs Spotify, which
knows the friends, and an account of spotiplayer, which stores the note.

`gui/src/notes.rs` and `gui/ui/notes.slint` are the app, `core/src/notes.rs` is the client,
`supabase/migrations/20261231110000_notes.sql` has the tables and functions.

## Who sees what

- Friends are who the user follows at Spotify and who follows back. A note comes with the
  names of everybody the user follows, and only they can see it. Whoever looks says whom
  they follow, which is not stored. So whom somebody follows is only on the server while
  there is a note.
- Mentions do not change who sees a note. The app tells those who are mentioned when it
  looks for notes: every 5 minutes, and when the menu opens. There is no push message.
- Hearts and replies are only seen by who wrote the note, and are gone with it.
- Names and pictures come from Spotify. The server only has the name of the account.

## Who is who

Nobody may pose as somebody else, or they would see notes that are not for them. So the
user signs in to Spotify in the browser once more, without any permissions. The app only
gets a code. The function `link-spotify` turns it into a token, asks Spotify for the name
and forgets the token. The token the app plays music with never leaves the device.

An account at Spotify belongs to one account of spotiplayer: the last that proved it.
"Stop using notes and chats" and deleting the account remove the name, the note, all answers and all chats.

## Deploying

`supabase/functions/link-spotify` checks itself who asks, so it is deployed with
`--no-verify-jwt`. It needs no secrets beside those that Supabase sets.
