# Design

Measured from screenshots of the original Android app (891 px wide). The play
button is 139 px and known to be 64 dp, so the screen is 411 dp wide and 1 dp is
2.17 px. All values below are in dp, which are Slint's `px`. The app uses English
texts and Figtree; the original has its own font.

## Colours

| Use | Colour |
|---|---|
| Page | `#121212` |
| Shortcut on Home, input on a page | `#2a2a2a` |
| Chip, also pills that choose | `#2a2a2a` in the library, `#333333` on Home; selected `#1ed760` with black text |
| Card in the player | `#282828` |
| Sheet, drawer | `#1f1f1f` |
| Text, secondary text | `#ffffff`, `#b3b3b3` |
| Accent | `#1ed760` |
| Dimmed page below a sheet | black, 65 % |
| Bottom bar | transparent to black, the page shows through |

The colour of a playlist or the mini player comes from the cover and is dark
enough for white text (original example: `#551814`).

The table is the dark design, which is the usual one. The light one comes from
the same values in `theme.slint`: `Theme.grey` mirrors the greys, `Theme.tinted`
washes out the colours of covers, `Theme.shade` lies over pictures and is white
there, and each accent has a darker shade. Never write white or black for text in
a page; only what is on a fixed colour keeps it. The DJ desk and the stories of
the recap are dark in both. Text needs a contrast of 4.5:1.

## Every page

- Status bar 58, content starts right below it.
- Side margin 16.
- Bottom: navigation 60 high (icon 24, text 11, gap 4), below it the bar of the
  system. Mini player above it, 8 from each side.
- Navigation: Home, Search, Your Library, Create. The active one is white with a
  filled icon, the others are grey.

## Mini player

56 high, corners 6, margin 8 at the sides. Cover 40 with corners 4, 8 from the
left. Title 13 bold, artist 13 at 70 % white, text starts at 60. On the right
devices, saved (green circle with a check mark, 22) and play or pause, 40 apart.
Progress: 2 high at the bottom edge, 8 from the sides, white on 30 % white.

## Home

- Picture of the user 32, then chips 32 high with 8 between them: All, Music,
  Podcasts.
- Shortcuts in two columns, 48 high, 8 between them, corners 4, cover 48, text 13
  bold in up to two lines. The one that plays has three green bars.
- Section titles 20 bold, 40 above and 12 below.
- Cards in a row that scrolls sideways: cover 164, 16 between them, text below.

## Search

- Picture 32, title 24 bold; field 48 high, white, corners 4, text 16 bold
  `#535353`, 16 below the header.
- Tiles in two columns, 68 high, 16 between them, corners 6, text 16 bold.

## Your Library

- Picture 32, title 24 bold, on the right search and plus, 24.
- Chips 32 high, 8 between them, below the header.
- Sort order 13 bold with an icon, and list or grid on the right.
- Rows 80 high: cover 64 with corners 4 (artists are round), 12 to the text.
  Title 16, below 13 grey "Playlist • Name". Green title for what is playing.

## Playlist, album

- Gradient from the colour of the cover down to the page, over 420.
- Cover 256, centred, 24 below the status bar, corners 4, with a shadow. Back 40
  round at the left, dark.
- Title 22 bold, artist 13 bold, length 13 grey, 16 above the buttons.
- Buttons: download and menu 24 on the left; shuffle 24 and play 48 (green) on
  the right.
- Chips 32 high.
- Rows 64 high: cover 48, title 16, artist 13, menu at the right.

## Podcast

- Search field 42 high at the top, cover 112 on the left of the title (24 bold).
- Episodes: title 16, two lines of description 13, date and length 12, then
  buttons, play 32 white. Line between them.

## Player

- Closing arrow at the left, "Playing from playlist" 11 and its name 13 bold in
  the middle, menu at the right; all 32 below the status bar.
- Cover as wide as the page minus 24 at each side, corners 8. (The original
  shows a video for some songs; there is none here.)
- Title 20 bold, artist 16 at 70 % white, like 30 round at the right.
- Progress line 4 high with a knob of 8; times 11 below it.
- Shuffle 24, back 36, play 64 white, next 36, repeat 24, spread over the width.
  Active ones are green with a dot below.
- Below: devices at the left, share and queue at the right, 20.
- Then cards with 16 around them, corners 16, `#282828`: lyrics in the colour of
  the cover, about the artist, next in the queue.
- Podcasts: speed, back and forward by 15 seconds and sleep timer instead of
  shuffle, back, next and repeat.

## Sheets

From the bottom, corners 16 above, handle 36 x 4. Create: a card 8 from the
sides with corners 16; rows with a round icon of 48, title 16 bold and text 13.

## Drawer

Behind the picture of the user, 90 % wide, `#1f1f1f`: name, recently played,
settings; rows 48 high with icons of 24.

## Words

- No sentence says what a control does or what happens next. An icon, a title or a
  switch does. Questions before something is deleted stay.
- An empty page is `Empty`: an icon and two or three words.
- Parts of a page have a `GroupTitle`; rows of settings are 56 high.
- Menus are in groups with a line between them (`group_of` in `menu.rs`).
- A tap beside a sheet closes it.

## Messages and notes

- A bubble hugs its text. Corners between messages of one person are small; the
  picture stands at the last of them.
- Below the last own message: a ring while it is sent, a check when it is there, the
  face of the other person when it was read. The time shows after a tap.
- A new message grows out of the field at the bottom.
- `Balloon` is the speech bubble of notes: only its tail touches the picture, green
  if the user is mentioned. What somebody wrote comes before their song.

## Motion

The parts are in `theme.slint`, so that everything moves alike.

- Pages: `Reveal` with `page: true`. They glide in from the side they lie on: the
  right to go on, the left to go back, tabs from where the tab is (`Motion.way`).
- Rows, cards and tiles: `Rise`, or `order` of a row. They come up one after
  another, 35 ms apart, only while `Motion.fresh`. What is created by scrolling is
  simply there.
- What is touched gives way in 100 ms and springs back (`Theme.spring`).
- What changes plays a `Beat`: icons pop, badges and tabs hop, a like bursts.
- Sheets: rows further down follow later. It depends on how far the sheet is open,
  so it also works on the way back.
- Nothing moves while nothing happens. Loops cost battery.
- Sizes and places move, not scales or rotations: the renderer of computers has
  neither.
