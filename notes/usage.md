# Usage statistics

`gui/src/usage.rs` tells the developers once a day that the app is used, with or without
an account. A note says so before the first report. Until it is answered, and after "Turn
off", nothing is sent. Settings > About changes it. The choice stays on the device: it is
neither synced nor in backups, so that nothing turns it on again.

## What is sent

| | |
|---|---|
| `system`, `app` | Android, Windows or Linux, and the version of the app |
| `source` | `spotify`, `youtube` (without Spotify) or `none` |
| `account` | Whether there is an account of spotiplayer, not which one |
| `fresh` | The app was not there before it began to count |
| `gap` | Days since the last report |
| `features` | Names of what was used since then, each with the days since it was reported before |

Never what is played or searched, names, or anything that identifies the device. As with
any request, the server sees the IP address; the table does not have it. A private session
notes nothing. The demo and debug builds send nothing, and the command line program does
not count.

## Counting without knowing who

A device is counted once in the last 30 days by its first report there: the one that has no
predecessor or whose predecessor (`day - gap`) is older than that. Features are counted in
the same way.

- *Installations* are first reports. Whoever installs the app anew counts again, and
  nobody notices when it is removed. Older installations count on the day they update.
- What is used on one day is in the report of the next day on which the app runs.
- System, source and account are those of the first report within the span.
- Anybody can call `report`, so the numbers can be forged. It checks what it gets and takes
  at most 20000 reports a day. Reports are deleted after 100 days; the sums of new
  installations stay.

## Crashes

When a panic happens in a release build, `gui/src/crash.rs` keeps where: the line in the
source code, what kind of failure, the version, and whether the app ended or only something
in the background. It is sent at the next start under the same switch, without waiting for
the daily report. The text of a failure can have names of songs or files in it, so only
texts that are fixed in the code are sent. At most five are kept until they are sent.

Crashes of the system's or C libraries, of the Java part and for lack of memory are not
noticed, nor are those before the app has read its settings folder.

## A new feature

Call `usage::used("name")` where it is used, or add a setting to `switched_on`, and put its
name into `FEATURES` in `tools/metrics.html`.
