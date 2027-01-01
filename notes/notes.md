# Notes

A line of up to 60 letters, a song or both, which friends see for 24 hours above the
picture in the menu at the left. Everybody has one at a time. It needs Spotify, which
knows the friends, and an account of spotiplayer, which stores the note.

`gui/src/notes.rs` and `gui/ui/notes.slint` are the app, `core/src/notes.rs` is the client,
`supabase/migrations/20261231110000_notes.sql` has the tables and functions.

## The song

Any song of Spotify can be searched for. 30 seconds of it are heard (`CLIP_MS`), as many
as at Instagram. The server only has the start. `gui/src/clip.rs` plays that part when a
note opens and while one is written, with the line that is sung.

Meanwhile the queue and the place in the own song wait in the player (`Command::Clip` in
`player/src/machine.rs`), and go on once the part is over, the sheet closes or anything
else is played. A clip does not count for the statistics, scrobbles or the history, and
Spotify is not told of it. There is none in a Jam, on other devices or while several
devices play together.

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
