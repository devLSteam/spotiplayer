// Guests vote on the next song. The app that plays is reached over two open
// channels of Supabase Realtime, whose names are in the address after the #.
// See core/src/party.rs.
const HOST = "cmckphcavujmjuazsbjq.supabase.co";
// Not a secret: it only says which project is meant.
const KEY = "sb_publishable_dlmCA0cn4K230WEiJJliAQ_-VShvSF2";
const $ = (what) => document.querySelector(what);
const key = /^#[0-9a-f]{24}$/.test(location.hash) ? location.hash.slice(1) : "";
const number = () => [...crypto.getRandomValues(new Uint8Array(12))].map((n) => n.toString(16).padStart(2, "0")).join("");

const kept = (name) => { try { return localStorage[name]; } catch { return undefined; } };
const keep = (name, value) => { try { localStorage[name] = value; } catch {} };
const who = kept("who") || number();
keep("who", who);
let name = kept("name") || "";
let votes = [];
try { votes = JSON.parse(kept("votes") || "{}")[key] || []; } catch {}

let room, at = 0, found = [], saying, over = !key;
// Suggested just now, so the app may not show them yet
const fresh = new Set();
// Questions that wait for their answer
const asked = new Map();

function say(text) {
  $("#says").textContent = text;
  $("#says").hidden = !text;
  clearTimeout(saying);
  if (text) saying = setTimeout(() => say(""), 4000);
}

async function tell(what) {
  try {
    const answer = await fetch(`https://${HOST}/realtime/v1/api/broadcast`, {
      method: "POST",
      headers: { apikey: KEY, "Content-Type": "application/json" },
      body: JSON.stringify({ messages: [{ topic: "votes:" + key, event: "m", payload: { who, name, ...what }, private: false }] }),
    });
    if (!answer.ok) throw answer.status;
    return true;
  } catch {
    say("Not connected");
    return false;
  }
}

// Resolves with the answer, or with nothing.
async function ask(what) {
  const own = number();
  const answer = new Promise((done) => {
    asked.set(own, done);
    setTimeout(done, 15000);
  });
  const sent = await tell({ ...what, ask: own });
  const got = sent && await answer;
  asked.delete(own);
  return got;
}

function hear(what) {
  if (what.over) { over = true; show(); return; }
  if (what.ask) { asked.get(what.ask)?.(what); if (what.problem && asked.has(what.ask)) say(what.problem); return; }
  if (!what.room) return;
  room = what.room;
  at = Date.now();
  over = false;
  // What has played can be voted for again.
  const own = votes.filter((uri) => fresh.has(uri) || room.next.some((song) => song.uri == uri));
  if (own.length != votes.length) { votes = own; keepVotes(); }
  show();
}

const keepVotes = () => keep("votes", JSON.stringify({ [key]: votes }));

// Asks for the room until it is there, as a message can get lost.
let greeting;
function greet(pause = 1500) {
  clearTimeout(greeting);
  const before = at;
  tell({ new: true, votes });
  greeting = setTimeout(() => {
    if (at == before && !over && !document.hidden) greet(Math.min(pause * 1.6, 25000));
  }, pause);
}

let socket, wait = 1000, beating;
function join() {
  if (over || socket) return;
  const mine = socket = new WebSocket(`wss://${HOST}/realtime/v1/websocket?apikey=${KEY}&vsn=1.0.0`);
  const topic = "realtime:party:" + key;
  let count = 1, last = Date.now();
  const send = (topic, event, payload) => mine.send(JSON.stringify({ topic, event, payload, ref: String(count++), join_ref: "1" }));
  mine.onopen = () => {
    send(topic, "phx_join", { config: { broadcast: { ack: false, self: false }, presence: { enabled: false }, private: false } });
    beating = setInterval(() => {
      if (Date.now() - last > 50000) mine.close();
      else send("phoenix", "heartbeat", {});
    }, 20000);
  };
  mine.onmessage = (message) => {
    last = Date.now();
    const { topic: from, event, payload, ref } = JSON.parse(message.data);
    if (from != topic) return;
    if (event == "phx_reply" && ref == "1") {
      if (payload.status != "ok") return mine.close();
      wait = 1000;
      greet();
    } else if (event == "broadcast" && payload.event == "m") hear(payload.payload);
    else if (event == "phx_close" || event == "phx_error") mine.close();
  };
  mine.onclose = () => {
    clearInterval(beating);
    socket = undefined;
    setTimeout(join, wait);
    wait = Math.min(wait * 2, 30000);
  };
}

function picture(place, song) {
  const address = song && /^https:\/\/([\w-]+\.)*(scdn\.co|spotifycdn\.com)\/[\w./-]+$/.test(song.cover || "") ? `url("${song.cover}")` : "";
  if (place.style.backgroundImage != address) place.style.backgroundImage = address;
}

function vote(uri) {
  const mine = votes.includes(uri);
  votes = mine ? votes.filter((one) => one != uri) : [...votes, uri];
  keepVotes();
  // Seen at once; the app says later how it is.
  const song = room.next.find((song) => song.uri == uri);
  if (song) song.votes = Math.max(0, song.votes + (mine ? -1 : 1));
  show();
  tell({ votes });
}

function suggest(uri) {
  fresh.add(uri);
  setTimeout(() => fresh.delete(uri), 15000);
  votes = [...votes, uri];
  keepVotes();
  ask({ suggest: uri }).then((answer) => {
    if (answer?.problem) { votes = votes.filter((one) => one != uri); keepVotes(); }
  });
  say("Added");
}

function row(song) {
  const li = document.createElement("li"), image = document.createElement("div"), words = document.createElement("div");
  const title = document.createElement("b"), artist = document.createElement("span"), button = document.createElement("button");
  image.className = "cover"; words.className = "words"; picture(image, song);
  title.className = "cut"; title.textContent = song.title;
  artist.className = "muted cut"; artist.style.display = "block";
  artist.textContent = song.from ? song.artist + " • " + song.from : song.artist;
  words.append(title, artist);
  const comes = song.votes !== undefined;
  button.className = "vote" + (song.mine ? " mine" : "") + (comes ? "" : " new");
  button.textContent = comes ? song.votes : "Add";
  button.setAttribute("aria-label", (comes ? "Vote for " : "Add ") + song.title);
  if (comes) button.setAttribute("aria-pressed", song.mine);
  button.onclick = () => comes ? vote(song.uri) : suggest(song.uri);
  li.append(image, words, button);
  return li;
}

function fill(list, songs) {
  // Rows that stay the same are left alone, so that no tap is lost.
  const keys = songs.map((song) => JSON.stringify(song));
  const old = new Map([...list.children].map((li) => [li.key, li]));
  const rows = songs.map((song, i) => old.get(keys[i]) || Object.assign(row(song), { key: keys[i] }));
  if (rows.length != list.children.length || rows.some((li, i) => li != list.children[i])) list.replaceChildren(...rows);
}

function line() {
  if (!room) return;
  const now = room.position + (room.playing ? Date.now() - at : 0);
  $("#line i").style.width = (room.duration ? Math.min(100, now / room.duration * 100) : 0) + "%";
}

function show() {
  $("#wait").hidden = !!room && !over;
  $("#wait").textContent = over ? "The voting is over" : "Connecting…";
  if (over || !room) { $("#join").hidden = $("#room").hidden = $("#find").hidden = true; return; }
  const title = room.host ? room.host + "'s Jam" : "Jam";
  document.title = title;
  $("#join h1").textContent = title;
  $("#join").hidden = !!name;
  $("#room").hidden = !name || !$("#find").hidden;
  $("#now h1").textContent = room.now ? room.now.title : "Nothing is playing";
  $("#now p").textContent = room.now ? room.now.artist : "";
  picture($("#now .cover"), room.now);
  line();
  $("#suggest").hidden = !room.suggest;
  const next = room.next.map((song) => ({ ...song, mine: votes.includes(song.uri) }));
  fill($("#next"), next);
  fill($("#found"), found.map((song) => next.find((one) => one.uri == song.uri) || song));
}

$("#join").onsubmit = (e) => {
  e.preventDefault();
  name = $("#name").value.trim();
  keep("name", name);
  if (name) { show(); tell({}); }
};
$("#suggest").onclick = () => { $("#find").hidden = false; $("#room").hidden = true; $("#words").focus(); };
$("#close").onclick = () => { $("#find").hidden = true; show(); };
$("#find form").onsubmit = (e) => { e.preventDefault(); $("#words").blur(); };
let typing;
$("#words").oninput = () => {
  clearTimeout(typing);
  typing = setTimeout(async () => {
    const words = $("#words").value.trim();
    const answer = words.length > 1 ? await ask({ words }) : { found: [] };
    if (words != $("#words").value.trim() || !answer) return;
    found = answer.found || [];
    show();
    if (words.length > 1 && !found.length) say("Nothing found");
  }, 600);
};

show();
join();
setInterval(line, 1000);
setInterval(() => {
  if (over || document.hidden) return;
  // The app speaks every 20 seconds.
  if (room && Date.now() - at > 70000) { room = undefined; show(); greet(); }
  else if (room) tell({ votes });
}, 25000);
document.onvisibilitychange = () => {
  if (document.hidden || over) return;
  if (socket?.readyState == WebSocket.OPEN) greet();
  else join();
};
addEventListener("hashchange", () => location.reload());
