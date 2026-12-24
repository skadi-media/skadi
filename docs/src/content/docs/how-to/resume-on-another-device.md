---
title: Continue on another device
description: Start a film on the phone and continue it in the browser, or the other way.
---

Skadi keeps where each household member is in a film or an episode. The web
app and the Android app both report to the server and both read from it. So a
film started on one shows on Home of the other, at the same place.

Audiobooks are not part of this. The phone keeps its listening position for
itself.

## What you see

- **Home**, on the web and on the phone, shows the films and episodes you
  started on any device.
- A film or an episode resumes at the place of the latest play, whichever
  device made it.
- **Remove from Home** on one device removes the item on the others. Play it
  again and it is back.

Each member has their own list. With no household accounts (open mode) there
is one shared list.

## The phone without a connection

The phone keeps a copy of your list.

- Home and resume work with no connection.
- A play made with no connection is kept on the phone. It is sent when the
  phone reaches the server again: when the network comes back, when you open
  the app, or when a player closes.
- If you played the same item on a different device in that time, the later
  play wins.

## When the phone talks to the server

- While a film or an episode plays: every 10 seconds.
- When the player closes, and when a film or an episode ends.
- When the app comes to the front, and every 5 minutes while it is open.
- When the network comes back.

## The first time

After the update, the phone sends the progress that it held from before, each
item with the time you played it. An item that you played later in the browser
keeps the browser's place.

## Sign out

Sign out sends what the server does not have yet, then deletes the video
progress from the phone. The next member who signs in on that phone sees their
own list. Downloads and audiobook positions stay.

## The API

`GET /api/v1/progress`, `PUT /api/v1/progress/{key}` and `DELETE
/api/v1/progress/{key}`. The key is `movie:<movie id>:<edition id>` or
`episode:<series id>:<episode id>`. See the API reference.
