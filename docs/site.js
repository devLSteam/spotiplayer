'use strict';
// The page with the files. The only place to change after moving to another repository.
const RELEASES = 'https://gitlab.com/lsdevteam/spotiplayer/-/releases';
document.querySelectorAll('[data-release]').forEach((a) => { a.href = RELEASES; });

const $ = (id) => document.getElementById(id);
const icon = (name) => `<i style="--i:url(icons/${name}.svg)"></i>`;

$('tiles').innerHTML = [
  ['Moving lyrics', 'mic-vocal', '#dc148c'], ['Lossless', 'audio-lines', '#0d73ec'],
  ['3D sound', 'headphones', '#8400e7'], ['Sound studio', 'sliders-horizontal', '#e13300'],
  ['Audio dramas', 'book', '#1e3264'], ['Your listening', 'history', '#148a08'],
  ['Spotify Connect', 'cast', '#477d95'], ['Jam', 'people', '#b02897'],
  ['Smart Shuffle', 'shuffle-smart', '#a56752'], ['Android Auto', 'tv', '#503750'],
  ['Widgets', 'smartphone', '#ba5d07'], ['Podcasts and audiobooks', 'radio', '#006450'],
].map(([name, sign, colour]) => `<li style="--t:${colour}">${name}${icon(sign)}</li>`).join('');

// A sample of a download. Title, artist, seconds and colours of the cover.
const SONGS = [
  ['Hollow Harbour', 'Lowland Choir', 237, '#4b3fa8,#a8457e'],
  ['Velvet Lights', 'Paper Harbour', 194, '#b4513c,#3b1d4a'],
  ['Distant Rooms', 'Ida Example', 221, '#2f7f86,#16323f'],
  ['Slow Mountains', 'Mock Orchestra', 268, '#c2a13a,#5a3a12'],
];
// Kilobits in a second. Lossless differs from song to song, about 7 MB a minute.
const QUALITIES = [['Lossless', 933], ['320 kbit/s', 320], ['160 kbit/s', 160], ['96 kbit/s', 96]];
let quality = 1;
let running = 0;
const size = (song) => (song[2] * QUALITIES[quality][1]) / 8000;
const all = () => SONGS.reduce((sum, song) => sum + size(song), 0);

$('quality').innerHTML = QUALITIES.map(([name]) => `<button class="pill">${name}</button>`).join('');
$('songs').innerHTML = SONGS.map(([name, artist, , colours]) =>
  `<li><span class="cover" style="background:linear-gradient(135deg,${colours})"></span><span>${name}<span>${artist}</span><div class="line"></div></span><span></span></li>`).join('');
const buttons = [...$('quality').children];
const rows = [...$('songs').children];

function button(sign, label) {
  $('start').innerHTML = icon(sign);
  $('start').setAttribute('aria-label', label);
}
// Shows the songs with this many megabytes loaded, and says how many are complete.
function show(loaded) {
  let left = loaded;
  let complete = 0;
  rows.forEach((row, n) => {
    const whole = size(SONGS[n]);
    const part = Math.min(1, left / whole);
    left = Math.max(0, left - whole);
    complete += part === 1;
    row.querySelector('.line').style.setProperty('--p', `${part * 100}%`);
    row.lastChild.textContent = `${whole.toFixed(1)} MB`;
    row.lastChild.classList.toggle('done', part === 1);
  });
  return complete;
}
function stop() {
  cancelAnimationFrame(running);
  running = 0;
  show(0);
  buttons.forEach((b, n) => b.setAttribute('aria-pressed', n === quality));
  $('state').textContent = `${SONGS.length} songs, ${all().toFixed(0)} MB`;
  button('download', 'Download the sample');
}
function start() {
  const began = performance.now();
  let before = -1;
  button('square', 'Stop');
  const step = (now) => {
    const complete = show(Math.max(0, now - began) / 6000 * all());
    if (complete !== before) $('state').textContent = `${before = complete} of ${SONGS.length} downloaded`;
    if (complete < SONGS.length) { running = requestAnimationFrame(step); return; }
    running = 0;
    button('refresh-cw', 'Start again');
  };
  running = requestAnimationFrame(step);
}
buttons.forEach((b, n) => { b.onclick = () => { quality = n; stop(); }; });
$('start').onclick = () => (running ? stop() : start());
stop();
