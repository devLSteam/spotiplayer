'use strict';
const $ = (id) => document.getElementById(id);
const all = (what, where = document) => [...where.querySelectorAll(what)];
const icon = (name) => `<i style="--i:url(icons/${name}.svg)"></i>`;
const still = matchMedia('(prefers-reduced-motion: reduce)');
const clamp = (v, from = 0, to = 1) => Math.min(to, Math.max(from, v));
const smooth = (from, to, v) => { const t = clamp((v - from) / (to - from)); return t * t * (3 - 2 * t); };
const mix = (a, b, t) => a + (b - a) * t;
document.documentElement.classList.add('js');

/* ---- Light: a brightness for every point, turned into colours ---- */

const SHADER = `#version 300 es
precision highp float;
uniform vec2 size; uniform float time, scale;
uniform float flow, ripple, rings, gain, foot, head, phase;
uniform vec3 disc; uniform vec3 ramp[6]; uniform sampler2D words;
out vec4 color;
float liquid(vec2 p){
  float t = time * .16;
  vec2 q = p * 1.35 + vec2(t * .5, -t * .22);
  q += vec2(sin(q.y * 1.7 + t * 1.3), cos(q.x * 1.3 - t)) * .55;
  q += vec2(sin(q.y * 2.3 - t * .9), sin(q.x * 1.9 + t * 1.1)) * .24;
  float a = sin(q.x * 1.5 + q.y * 2.6) * .58 + sin(q.y * 3.1 - q.x * 1.3 + 1.4) * .42;
  return smoothstep(-.62, .86, a);
}
float crescent(float x, float away){
  float far = length(vec2(x * .62, away + .1));
  float wave = .5 + .5 * cos(far * 19. - time * .8);
  float fan = x / max(.12, 1.05 - away * 1.15);
  return wave * exp(-away * 2.2) * exp(-fan * fan * 1.5) * 1.35 * smoothstep(.78, .3, away);
}
vec3 shade(float v){
  float at = clamp(v, 0., 1.) * 5.;
  vec3 c = ramp[0];
  for (int i = 0; i < 5; i++) c = mix(c, ramp[i + 1], smoothstep(0., 1., at - float(i)));
  return c;
}
void main(){
  vec2 p = vec2(gl_FragCoord.x, size.y - gl_FragCoord.y);
  float unit = min(size.x * 1.25, size.y);
  float v = 0.;
  if (flow > 0.) v += flow * liquid((p - size * .5) / unit);
  if (ripple > 0.) {
    float x = (p.x - size.x * .5) / unit * 1.9;
    v += ripple * (crescent(x, p.y / unit * 1.9) + crescent(x, (size.y - p.y) / unit * 1.9));
  }
  if (rings > 0.) {
    float far = length(p / scale - disc.xy) / disc.z - 1.;
    v += rings * (.5 + .5 * cos(far * 11. - phase)) * exp(-max(far, 0.) * 2.3) * smoothstep(-.12, .02, far);
  }
  v *= gain;
  v *= mix(1., smoothstep(0., .2, (size.y - p.y) / size.y - foot), step(.001, foot));
  v *= mix(1., smoothstep(-.02, .16, p.y / size.y), head);
  // Letters lift the light around them, and it falls to dark at their edge
  vec2 near = texture(words, p / size).rg;
  v = max(v, smoothstep(.02, .5, near.r) * .92);
  v *= 1. - smoothstep(.04, .5, near.g);
  color = vec4(shade(v), 1.);
}`;

const RAMPS = [
  ['#121212', '#b8504f', '#12d870', '#4f8bff', '#a8f4fb', '#b3c4ff'],
  ['#121212', '#5a45d6', '#7db4e8', '#5f8a00', '#b9e8b0', '#e4fff2'],
].map((ramp) => ramp.flatMap((c) => [1, 3, 5].map((n) => parseInt(c.slice(n, n + 2), 16) / 255)));

const look = (ramp, values) => ({ flow: 0, ripple: 0, rings: 0, gain: 1, foot: 0, head: 0, ...values, ramp: RAMPS[ramp] });
const LOOKS = {
  flow: look(0, { flow: 1, foot: 0.12 }),
  flow2: look(0, { flow: 1, foot: 0.16 }),
  flow3: look(0, { flow: 1, foot: 0.3 }),
  ripple: look(1, { ripple: 0.9, foot: 0.22 }),
  deep: look(1, { ripple: 0.6, foot: 0.3 }),
  record: look(1, { rings: 1, foot: 0.08 }),
};
function between(a, b, t) {
  if (t <= 0) return a;
  if (t >= 1) return b;
  const c = {};
  for (const key in a) c[key] = key === 'ramp' ? a.ramp.map((v, n) => mix(v, b.ramp[n], t)) : mix(a[key], b[key], t);
  return c;
}

// A word as two soft shadows: a wide one in red and a narrow one in green.
function shadowOf(word, wide, high, scale) {
  const box = word.viewBox.baseVal;
  scale = Math.min(scale, 1100 / Math.max(wide, high));
  const pad = Math.ceil(70 * scale);
  const c = document.createElement('canvas');
  c.width = Math.ceil(wide * scale) + pad * 2;
  c.height = Math.ceil(high * scale) + pad * 2;
  const g = c.getContext('2d');
  const path = new Path2D(word.firstElementChild.getAttribute('d'));
  const away = c.width * 2;
  g.globalCompositeOperation = 'lighter';
  const soft = clamp(Math.min(high / 260, wide / 800), 0.4, 1);
  for (const [colour, blur] of [['#f00', 52 * soft], ['#0f0', 13 * soft]]) {
    g.setTransform(wide * scale / box.width, 0, 0, high * scale / box.height, pad - away, pad);
    g.translate(-box.x, -box.y);
    g.shadowColor = colour;
    g.shadowBlur = blur * scale;
    g.shadowOffsetX = away;
    g.fill(path);
  }
  return { c, pad: pad / scale, wide, high, by: scale };
}

class Light {
  constructor(canvas, sharp) {
    this.canvas = canvas;
    this.sharp = sharp;
    this.words = [];
    this.disc = [0, 0, 1];
    this.phase = 0;
    this.mask = document.createElement('canvas');
    this.pen = this.mask.getContext('2d');
    canvas.addEventListener('webglcontextlost', (e) => { e.preventDefault(); this.gl = null; lit(); });
    canvas.addEventListener('webglcontextrestored', () => { this.begin(); this.had = undefined; lit(); });
    this.begin();
  }
  begin() {
    const gl = this.canvas.getContext('webgl2', { alpha: false, antialias: false, powerPreference: 'low-power' });
    if (!gl) return;
    const program = gl.createProgram();
    for (const [kind, text] of [[gl.VERTEX_SHADER, '#version 300 es\nvoid main(){gl_Position=vec4(vec2(gl_VertexID%2,gl_VertexID/2)*4.-1.,0,1);}'], [gl.FRAGMENT_SHADER, SHADER]]) {
      const shader = gl.createShader(kind);
      gl.shaderSource(shader, text);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return;
    gl.useProgram(program);
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const [name, value] of [[gl.TEXTURE_MIN_FILTER, gl.LINEAR], [gl.TEXTURE_MAG_FILTER, gl.LINEAR], [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE]]) gl.texParameteri(gl.TEXTURE_2D, name, value);
    this.at = (name) => (this.places[name] ??= gl.getUniformLocation(program, name));
    this.places = {};
    this.gl = gl;
  }
  draw(now, time) {
    const { gl, canvas, mask, pen } = this;
    if (!gl) return;
    const wide = canvas.clientWidth;
    const high = canvas.clientHeight;
    const size = [Math.round(wide * this.sharp), Math.round(high * this.sharp)];
    if (canvas.width !== size[0] || canvas.height !== size[1]) [canvas.width, canvas.height] = size;
    // Letters need a finer picture than the light
    const scale = Math.min(0.5, 640 / Math.max(wide, high));
    const m = [Math.round(wide * scale), Math.round(high * scale)];
    if (mask.width !== m[0] || mask.height !== m[1]) [mask.width, mask.height] = m;
    pen.globalAlpha = 1;
    pen.globalCompositeOperation = 'source-over';
    pen.fillStyle = '#000';
    pen.fillRect(0, 0, ...m);
    pen.globalCompositeOperation = 'lighter';
    const from = canvas.getBoundingClientRect();
    let any = false;
    for (const word of this.words) {
      const box = word.getBoundingClientRect();
      const strong = word.strong ?? 1;
      if (box.height < 4 || !box.width || strong < 0.01 || box.right < from.left - 80 || box.left > from.right + 80 || box.bottom < from.top - 80 || box.top > from.bottom + 80) continue;
      let s = word.shadow;
      if (!s || s.scale !== scale || s.wide / box.width > 1.4 || box.width / s.wide > 1.4 || s.high / box.height > 1.4 || box.height / s.high > 1.4) {
        s = word.shadow = shadowOf(word, box.width, box.height, scale);
        s.scale = scale;
      }
      const tall = box.height / s.high;
      const broad = box.width / s.wide;
      const more = scale / s.by;
      pen.globalAlpha = strong;
      pen.drawImage(s.c, (box.left - from.left - s.pad * broad) * scale, (box.top - from.top - s.pad * tall) * scale, s.c.width * broad * more, s.c.height * tall * more);
      any = true;
    }
    if (any || this.had !== false) gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, mask);
    this.had = any;
    gl.viewport(0, 0, ...size);
    gl.uniform2f(this.at('size'), ...size);
    gl.uniform1f(this.at('scale'), this.sharp);
    gl.uniform1f(this.at('time'), time);
    gl.uniform1f(this.at('phase'), this.phase);
    gl.uniform3f(this.at('disc'), ...this.disc);
    gl.uniform3fv(this.at('ramp'), now.ramp);
    for (const key in now) if (key !== 'ramp') gl.uniform1f(this.at(key), now[key]);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }
}

/* ---- The page ---- */

let dirty = true;
let last = 0;
let clock = 7;
let slow = 0;
const page = new Light($('field'), 0.5);
function lit() {
  document.documentElement.classList.toggle('lit', !!page.gl);
  dirty = true;
}
lit();

// Every device is a row of its own.
const four = all('.time .rows')[0];
const line = all('.word', four)[0];
for (let n = 1; n < 4; n++) {
  const more = line.cloneNode(true);
  more.style.setProperty('--y', n * 0.256);
  four.append(more);
}
all('.word', four).forEach((word) => word.style.setProperty('--s', 0.232));
all('.sung p').forEach((p) => { p.innerHTML = p.textContent.split(' ').map((word) => `<span>${word}</span>`).join(' '); });

page.words = all('h1 .word, .see .word, .slow .word, .time .word, .get .word');
const scenes = all('[data-field]');
const get = $('get');

/* ---- Small squares and dust, drawn over the light ---- */

const bits = $('bits');
const pen = bits.getContext('2d');
let seed = 7;
const random = () => { seed = (seed * 16807) % 2147483647; return seed / 2147483647; };
const DAYS = Array.from({ length: 365 }, () => 0.22 + 0.78 * random() ** 1.6);

// Looks like a code to scan, and has as many dark squares as the votes need.
const SIDE = 25;
function code(count) {
  const eyes = [[0, 0], [SIDE - 7, 0], [0, SIDE - 7]];
  const dark = [];
  const free = [];
  for (let y = 0; y < SIDE; y++) for (let x = 0; x < SIDE; x++) {
    const eye = eyes.find(([a, b]) => x >= a - 1 && x < a + 8 && y >= b - 1 && y < b + 8);
    if (!eye) { free.push([x, y, random()]); continue; }
    const ring = Math.max(Math.abs(x - eye[0] - 3), Math.abs(y - eye[1] - 3));
    if (ring === 3 || ring < 2) dark.push([x, y]);
  }
  free.sort((a, b) => a[2] - b[2]);
  return dark.concat(free.slice(0, count - dark.length)).map(([x, y]) => [x, y, random()]);
}

// The squares of a drawing in the page: x, y, side, opacity, colour and a number of its own
const squares = (svg) => all('path', svg).flatMap((path) => [...path.getAttribute('d').matchAll(/M(\S+) (\S+)h([\d.]+)/g)]
  .map((m) => [+m[1], +m[2], +m[3], +path.getAttribute('opacity'), path.getAttribute('fill'), random()]));
const SHELF = squares(all('.shelf')[0]);
const DISC = squares($('disc'));
const GRID = 25;
function square(x, y, side, strong, colour) {
  if (strong < 0.004 || x > show.W || y > show.H || x + side < 0 || y + side < 0) return;
  pen.globalAlpha = strong;
  pen.fillStyle = colour;
  pen.fillRect(x, y, side, side);
}

/* ---- Votes ---- */

const BEFORE = [5, 6, 2, 2];
const AFTER = [3, 4, 7, 1];
const mine = [0, 0, 0, 0];
const mineNow = [0, 0, 0, 0];
$('cols').innerHTML = AFTER.map((n) => `<button aria-pressed="false" aria-label="Vote, ${n} so far" style="--n:${n}"><span>${n}</span></button>`).join('');
const cols = all('#cols button');
cols.forEach((one, n) => {
  one.onclick = () => {
    mine[n] = 1 - mine[n];
    one.setAttribute('aria-pressed', !!mine[n]);
    one.style.setProperty('--n', AFTER[n] + mine[n]);
    if (!show.on) one.firstChild.textContent = AFTER[n] + mine[n];
  };
});

/* ---- The story of the page: scenes lie on top of each other and follow the scroll position ---- */

const HALF = 0.3;
const ease = (from, to, v) => smooth(from, to, v);
const put = (one, x, y, scale = 1, more = '') => { one.style.transform = `translate(${x.toFixed(1)}px,${y.toFixed(1)}px) scale(${scale.toFixed(4)}) ${more}`; };
const seen = (one, v) => { one.style.opacity = v.toFixed(3); };
const middle = (one, part = 0.5) => { const b = one.getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2, b.width * part]; };
const see = { from: LOOKS.flow, at: 0, turned: 1, all: [LOOKS.flow, look(1, { flow: 1, foot: 0.2 }), look(0, { ripple: 1, flow: 0.45, foot: 0.12 })] };
$('effect').onclick = () => { see.from = see.now(); see.at = (see.at + 1) % see.all.length; see.turned = 0; dirty = true; };
see.now = () => between(see.from, see.all[see.at], smooth(0, 1, see.turned));

const show = {
  on: false, at: 0, W: 1, H: 1, tall: false,
  // The name of a scene and how many screens it lasts
  parts: [['hero', 1.2], ['screens', 1.7], ['lyrics', 1.9], ['see', 1.6], ['desk', 1.5], ['remote', 1.3], ['slow', 1.5], ['mix', 1.3], ['vote', 2.1], ['time', 1.5], ['stats', 1.6], ['all', 1.8]],
  set() {
    const on = !still.matches;
    document.documentElement.classList.toggle('moving', on);
    if (!this.list) {
      let from = 0;
      this.list = this.parts.map(([name, long]) => {
        const part = { name, long, from, box: all(`.scene.${name}`)[0] };
        part.say = all('.say', part.box)[0];
        part.words = all('.word', part.box);
        from += long;
        return part;
      });
      this.long = from;
    }
    if (this.on && !on) all('#stage [style]').forEach((one) => { one.style.transform = one.style.opacity = one.style.top = ''; });
    this.on = on;
    $('show').style.height = on ? `calc(var(--tall)*${this.long + 1})` : '';
    this.size();
    dirty = true;
  },
  size() {
    this.W = $('stage').clientWidth;
    this.H = this.on ? $('stage').clientHeight : innerHeight;
    this.tall = this.W <= this.H;
    const sharp = Math.min(2, devicePixelRatio || 1);
    bits.width = this.W * sharp;
    bits.height = this.H * sharp;
    pen.setTransform(sharp, 0, 0, sharp, 0, 0);
    this.rowsWide = all('.all ul').map((ul) => ul.scrollWidth);
    const p = all('.sung p');
    this.lineHigh = p[0].offsetHeight;
    dirty = true;
  },
  step(step) {
    const { H, W } = this;
    const aim = clamp(scrollY / H, 0, this.long + 1.2);
    // The wheel of a mouse jumps, the scenes glide after it
    this.at = Math.abs(aim - this.at) > 4 ? aim : mix(this.at, aim, 1 - Math.exp(-step * 13));
    const at = this.at;
    let now = null;
    page.disc[2] ||= 1;
    pen.clearRect(0, 0, W, H);
    this.list.forEach((part, n) => {
      const till = part.from + part.long;
      const come = n ? smooth(part.from - HALF, part.from + HALF, at) : 1;
      const go = n < this.list.length - 1 ? smooth(till - HALF, till + HALF, at) : 0;
      const active = come > 0 && go < 1;
      const target = part.name === 'see' ? see.now() : LOOKS[part.box.dataset.field];
      if (come > 0) now = now ? between(now, target, come) : target;
      if (part.name === 'desk') desk.seen = active;
      if (active) {
        this[part.name]((at - part.from) / part.long, come, go, part, step);
        if (part.say) seen(part.say, smooth(0.5, 1, come) * (1 - smooth(0, 0.5, go)));
      }
      if (active !== part.active) {
        part.active = active;
        seen(part.box, active ? 1 : 0);
        if (!active) part.words.forEach((word) => { word.strong = 0; });
      }
      part.box.classList.toggle('near', come > 0.5 && go < 0.5);
    });
    return now;
  },
  strong(part, v) { part.words.forEach((word) => { word.strong = v; }); },

  // The loud row takes all the room, and the way goes on through its O
  hero(q, come, go, part, step) {
    const rows = all('.rows', part.box).find((one) => one.offsetHeight);
    const words = all('.word', rows);
    const loud = ease(0.02, 0.62, q);
    const wave = (n) => 1 + 0.4 * Math.sin((clock - 7) * 0.8 - n * 6.28 / words.length);
    stack(words, words.map((_, n) => (n === words.length - 1 ? mix(wave(n), 1, loud) : wave(n) * (1 - loud))), 0.03 * (1 - loud));
    const zoom = Math.exp(ease(0.58, 1.2, q) * 4.2);
    rows.style.transformOrigin = '36.3% 50%';
    put(rows, show.W * 0.137 * ease(0.58, 1, q), 0, zoom);
    seen(rows, 1 - ease(0.6, 0.9, go));
    this.strong(part, 1 - ease(1.3, 3.2, zoom));
    const foot = all('.foot', part.box)[0];
    seen(foot, 1 - ease(0.02, 0.2, q));
    foot.style.pointerEvents = q > 0.2 ? 'none' : '';
  },
  // From one square back to all of them
  screens(q, come, go, part) {
    const { W, H, tall } = this;
    const [across, down] = tall ? [18, 36] : [36, 18];
    const floor = part.say.offsetTop - 30;
    const small = Math.min((W - 2 * part.say.offsetLeft) / across, (floor - 92) / down);
    const large = Math.min(W, H) * 0.17;
    const way = ease(0.05, 0.92, (q * part.long + HALF) / (part.long + HALF));
    const cell = Math.exp(mix(Math.log(large), Math.log(small), way));
    // Straight from the green square to the middle
    const pan = (1 / cell - 1 / large) / (1 / small - 1 / large);
    const one = SHELF.find((s) => s[4] === '#1ed760');
    const at = [one[0] + 1.45, one[1] + 1.45];
    const size = cell * (1 - 0.8 * go);
    for (const [a, b, side, strong, colour, own] of SHELF) {
      // Every square has a depth of its own until all are in place
      const deep = 1 + (own - 0.3) * 1.1 * (1 - way) * (colour === one[4] ? 0 : 1);
      const x = (a + side / 2 - mix(at[0], 18, pan)) * deep;
      const y = (b + side / 2 - mix(at[1], 9, pan)) * deep;
      const s = size * side * deep;
      const [i, j] = tall ? [y, x] : [x, y];
      square(W / 2 + i * size - s / 2, mix(H / 2, 92 + (floor - 92) / 2, way) - H * 0.3 * go + j * size - s / 2, s, strong * smooth(own * 0.4, 0.6 + own * 0.4, come) * (1 - smooth(own * 0.4, 0.5 + own * 0.4, go)), colour);
    }
    pen.globalAlpha = 1;
    // Dark behind the name, as everywhere
    const foot = pen.createLinearGradient(0, floor, 0, floor + 26);
    foot.addColorStop(0, '#0000');
    foot.addColorStop(1, '#000');
    pen.globalCompositeOperation = 'destination-out';
    pen.fillStyle = foot;
    pen.fillRect(0, floor, W, H);
    pen.globalCompositeOperation = 'source-over';
  },
  // The words fill while the page is scrolled
  lyrics(q, come, go, part) {
    const words = all('.sung span', part.box);
    const sung = clamp((q - 0.06) / 0.84) * words.length;
    words.forEach((word, n) => { word.style.setProperty('--f', clamp(sung - n).toFixed(3)); });
    const lines = all('.sung p', part.box);
    let first = 0;
    let where = lines.length - 1;
    for (let n = 0; n < lines.length; n++) {
      const count = lines[n].children.length;
      if (sung < first + count) { where = n + smooth(0.55, 1, (sung - first) / count); break; }
      first += count;
    }
    const block = all('.sung', part.box)[0];
    put(block, 0, -(Math.min(where, lines.length - 1) * 0.5 + 1.4) * this.lineHigh + this.H * (0.55 * (1 - come) - 0.7 * go));
    lines.forEach((one, n) => seen(one, clamp(1.15 - Math.abs(n - where) * 0.3) * smooth(0.3, 0.85, come) * (1 - smooth(0.1, 0.7, go))));
  },
  // One long line that passes by
  see(q, come, go, part) {
    const word = part.words[0];
    const wide = word.parentNode.offsetWidth;
    const { W } = this;
    const way = clamp((q * part.long + HALF) / (part.long + 2 * HALF));
    put(word.parentNode, mix(W * 1.05, -wide - W * 0.05, way), 0);
    this.strong(part, 1);
  },
  // The record rolls in and turns with the page
  desk(q, come, go, part) {
    const { W, H } = this;
    const x = W * 1.05 * (1 - come);
    const size = record.offsetWidth;
    desk.rolled = -x / (size / 2) + q * 4;
    put($('deck'), x, 0);
    seen($('beat'), 1 - smooth(0, 0.3, go));
    const board = all('.board', part.box)[0];
    put(board, 0, H * 0.25 * (1 - smooth(0.4, 1, come)));
    seen(board, smooth(0.45, 1, come) * (1 - smooth(0, 0.5, go)));
    page.disc = middle(record, 0.52);
    this.round = page.disc;
    pen.globalAlpha = 1 - smooth(0.1, 0.6, go);
    pen.fillStyle = '#121212';
    pen.beginPath();
    pen.arc(...page.disc, 0, 7);
    pen.fill();
    if (!go) for (const [a, b, , strong, colour] of DISC) this.turned(...this.onDisc(a, b), strong, colour);
    pen.globalAlpha = 1;
  },
  // Middle, side and turn of a square of the record
  onDisc(a, b) {
    const cell = record.offsetWidth / GRID;
    const turn = desk.angle + desk.rolled;
    const [x, y] = [(a + 0.5 - GRID / 2) * cell, (b + 0.5 - GRID / 2) * cell];
    return [this.round[0] + x * Math.cos(turn) - y * Math.sin(turn), this.round[1] + x * Math.sin(turn) + y * Math.cos(turn), cell * 0.9, turn];
  },
  turned(x, y, side, turn, strong, colour) {
    if (strong < 0.004 || x < -side || x > this.W + side) return;
    const sharp = bits.width / this.W;
    const c = Math.cos(turn) * sharp;
    const s = Math.sin(turn) * sharp;
    pen.setTransform(c, s, -s, c, x * sharp, y * sharp);
    pen.globalAlpha = strong;
    pen.fillStyle = colour;
    pen.fillRect(-side / 2, -side / 2, side, side);
    pen.setTransform(sharp, 0, 0, sharp, 0, 0);
  },
  // The record becomes a phone, and a screen comes out of it. Both follow the same green square.
  remote(q, come, go, part) {
    const { W, H, tall } = this;
    const floor = part.say.offsetTop - 30;
    const left = part.say.offsetLeft;
    const high = floor - 92;
    const cell = tall ? Math.min(W * 0.4 / 9, high * 0.46 / 18) : Math.min(W * 0.17 / 9, high * 0.74 / 18);
    const big = tall ? Math.min((W - 2 * left) / 24, high * 0.46 / 15) : Math.min((W * 0.88 - 2 * left - cell * 9) / 24, high / 15);
    const apart = ease(0.12, 0.62, q);
    // Left, top, columns, rows and side of both, in their last place
    const both = cell * 9 + big * 24 + W * 0.07;
    const phone = [mix((W - cell * 9) / 2, tall ? (W - cell * 9) / 2 : (W - both) / 2, apart), tall ? mix(92 + (high - cell * 18) / 2, floor - cell * 18, apart) : 92 + (high - cell * 18) / 2 + (big * 15 - cell * 18) / 2 * apart, 9, 18, cell];
    const screen = [tall ? (W - big * 24) / 2 : (W + both) / 2 - big * 24, tall ? 92 : 92 + (high - big * 15) / 2, 24, 15, big];
    const spot = [0.5 + 0.34 * Math.cos(q * 5 + 0.6), 0.5 + 0.3 * Math.sin(q * 5 + 0.6)];
    const flat = (y) => mix(y, H / 2, smooth(0, 0.8, go));
    const fade = 1 - smooth(0.2, 0.8, go);
    let n = 0;
    const cellOf = ([x0, y0, columns, rows, side], x, y) => {
      const far = Math.hypot((x + 0.5 - spot[0] * columns) / rows, (y + 0.5 - spot[1] * rows) / rows);
      const wave = mix(0.25, 1, 0.5 + 0.5 * Math.cos(far * 13 - clock * 1.6));
      const me = smooth(1.05, 0.45, Math.max(Math.abs(x + 0.5 - spot[0] * columns), Math.abs(y + 0.5 - spot[1] * rows)));
      return [x0 + (x + 0.45) * side, y0 + (y + 0.45) * side, side * 0.9, wave, me];
    };
    const draw = (slab, x, y, second) => {
      if ((x === 0 || x === slab[2] - 1) && (y === 0 || y === slab[3] - 1)) return;
      const from = DISC[(n * 167) % DISC.length];
      const spare = n++ >= DISC.length;
      const own = from[5];
      let [px, py, side, wave, me] = cellOf(slab, x, y);
      if (second) {
        const home = cellOf(phone, Math.floor(x * 9 / 24), Math.floor(y * 18 / 15));
        const out = smooth(own * 0.4, own * 0.4 + 0.6, apart);
        [px, py, side] = [px, py, side].map((v, i) => mix(home[i], v, out));
        wave *= out;
      }
      const f = smooth(own * 0.4, own * 0.4 + 0.6, come);
      const [ax, ay, aside, turn] = this.onDisc(from[0], from[1]);
      const strong = mix(spare ? 0 : from[3], wave, f) * fade;
      const place = [mix(ax, px, f), flat(mix(ay, py, f)), mix(aside, side, f), (turn % 1.5708) * (1 - f)];
      this.turned(...place, strong * (1 - me * f), from[4] === '#1ed760' && f < 1 ? from[4] : '#a79df5');
      this.turned(...place, me * f * fade * (second ? apart : 1), '#1ed760');
    };
    for (let y = 0; y < 18; y++) for (let x = 0; x < 9; x++) draw(phone, x, y, false);
    for (let y = 0; y < 15; y++) for (let x = 0; x < 24; x++) draw(screen, x, y, true);
    pen.globalAlpha = 1;
    const to = [phone[0] + cell * 4.5, phone[1] + cell * 9, cell * 9.4];
    page.disc = this.round ? this.round.map((v, i) => mix(v, to[i], come)) : to;
  },
  // One word gives its room to the other
  slow(q, come, go, part) {
    const fast = ease(0.18, 0.82, q);
    stack(part.words, [mix(1, 0.07, fast), mix(0.07, 1, fast)], 0.03);
    const rows = all('.rows', part.box)[0];
    rows.style.transform = `scale(${mix(0.7, 1, come)},${Math.max(0.001, come * (1 - go))})`;
    seen(rows, smooth(0.3, 0.6, come) * (1 - smooth(0.3, 0.75, go)));
    this.strong(part, smooth(0.25, 0.7, come) * (1 - smooth(0.1, 0.75, go)));
  },
  // The second song takes the tempo of the first
  mix(q, come, go, part) {
    const { W } = this;
    const [one, two] = all('.lanes > div', part.box);
    const x = -q * W * 0.9;
    const tempo = ease(0.2, 0.62, q);
    one.style.transform = `translateX(${x}px) scaleY(${come})`;
    seen(one, come * mix(1, 0.12, ease(0.5, 0.95, q)) * (1 - go));
    two.style.transform = `translateX(${x + BAR * 8 * W + W * 0.75 * (1 - ease(0, 0.4, q))}px) scale(${mix(1.3, 1, tempo)},${1 - go})`;
    seen(two, mix(0.35, 1, tempo) * come);
  },
  // The code falls apart into votes
  vote(q, come, go, part, step) {
    const { W, H, tall } = this;
    const across = tall ? 5 : 7;
    const down = tall ? 4 : 3;
    const each = across * down;
    const dots = (this.codes ??= {})[each] ??= code(15 * each);
    const floor = part.say.offsetTop - 26;
    const cell = Math.min(W * 0.17 / across, (floor - 84 - 56) / (8.2 * down));
    const wide = cell * across;
    const step4 = Math.min(W * 0.225, Math.max(76, wide * 1.45));
    const left = (n) => W / 2 + (n - 1.5) * step4 - wide / 2;
    const big = Math.min(W * 0.66, floor - 130) / SIDE;
    const fall = ease(0.22, 0.5, q);
    const swap = ease(0.6, 0.88, q);
    let order = 0;
    // Where a square is when the votes are like this
    const place = (votes, index) => {
      let n = 0;
      let i = index;
      while (i >= votes[n] * each) { i -= votes[n] * each; n++; }
      return [n, left(n) + (i % across) * cell, floor - (Math.floor(i / across) + 1) * cell];
    };
    pen.fillStyle = '#a79df5';
    for (const [cx, cy, own] of dots) {
      const [, ax, ay] = place(BEFORE, order);
      const [, bx, by] = place(AFTER, order);
      order++;
      const f = smooth(own * 0.45, own * 0.45 + 0.55, fall);
      const s = smooth(own * 0.4, own * 0.4 + 0.6, swap);
      const c = smooth(own * 0.5, own * 0.5 + 0.5, come);
      const g = smooth(own * 0.5, own * 0.5 + 0.5, go);
      const x = mix(mix(W / 2 + (cx - SIDE / 2) * big + (own - 0.5) * W * (1 - c), ax, f), bx, s);
      const y = mix(mix(84 + (floor - 84) / 2 + (cy - SIDE / 2) * big + (1 - c) * H * 0.5 * (own - 0.3), ay, f), by, s) - Math.sin(s * 3.14) * 40 * own + g * H * 0.9;
      const side = mix(big, cell, f) * 0.9;
      pen.globalAlpha = c;
      pen.fillRect(x, y, side, side);
    }
    pen.globalAlpha = smooth(0.5, 0.56, q) * (1 - go);
    cols.forEach((one, n) => {
      mineNow[n] = mix(mineNow[n], mine[n], 1 - Math.exp(-step * 9));
      const votes = mix(BEFORE[n], AFTER[n], swap);
      const top = floor - Math.ceil(votes * down) * cell;
      pen.fillStyle = '#1ed760';
      if (mineNow[n] > 0.01) for (let i = 0; i < each; i++) pen.fillRect(left(n) + (i % across) * cell, top - (Math.floor(i / across) + 1) * cell - (1 - mineNow[n]) * 60, cell * 0.9, cell * 0.9 * mineNow[n]);
      const y = top - mineNow[n] * down * cell - 52;
      one.style.transform = `translate(${(left(n) + wide / 2 - W * 0.085).toFixed(1)}px,${y.toFixed(1)}px)`;
      one.style.height = `${floor - y}px`;
      const text = Math.round(votes) + mine[n];
      if (one.firstChild.textContent !== String(text)) { one.firstChild.textContent = text; one.setAttribute('aria-label', `Vote, ${text} so far`); }
      one.classList.toggle('next', swap > 0.9 && AFTER[n] + mine[n] === Math.max(...AFTER.map((v, i) => v + mine[i])));
      seen(one, smooth(0.5, 0.56, q) * (1 - smooth(0, 0.4, go)));
    });
    pen.globalAlpha = 1;
  },
  // Four devices fall into time
  time(q, come, go, part) {
    const { W } = this;
    const late = 1 - ease(0.05, 0.72, q);
    part.words.forEach((word, n) => {
      const own = [0.5, -0.65, 0.8, -0.4][n];
      const x = own * W * (late + (1 - come) * 1.4) + Math.sin(clock * 1.7 + n * 1.9 * late) * W * 0.012;
      word.style.setProperty('--x', `${x.toFixed(1)}px`);
      const tall = 0.232 * (1 - go);
      word.style.setProperty('--s', tall);
      word.style.setProperty('--y', n * 0.256 + (0.232 - tall) / 2);
    });
    seen(all('.rows', part.box)[0], 1 - smooth(0.3, 0.75, go));
    this.strong(part, 1 - smooth(0.1, 0.75, go));
  },
  // A year, day by day
  stats(q, come, go, part) {
    const { W, H } = this;
    const days = Math.round(365 * clamp(q / 0.82));
    const text = $('day');
    if (text.textContent !== String(days)) text.textContent = days;
    const side = parseFloat(getComputedStyle(part.box).paddingLeft);
    const floor = part.say.offsetTop - 30;
    const count = all('.count', part.box)[0];
    const high = count.offsetHeight;
    const room = [W - 2 * side, Math.min(H * 0.36, floor - 92 - high - 40)];
    const across = Math.ceil(Math.sqrt(365 * room[0] / room[1]));
    const cell = room[0] / across;
    const top = floor - Math.ceil(365 / across) * cell;
    for (let n = 0; n < 365; n++) {
      const born = clamp((365 * clamp(q / 0.82) - n) / 9);
      const x = side + (n % across) * cell;
      const y = top + Math.floor(n / across) * cell + go * H * 0.6 * DAYS[n];
      const s = cell * 0.84 * mix(0.35, 1, born);
      pen.globalAlpha = smooth(0.3, 1, come) * (1 - go) * mix(0.18, DAYS[n], born);
      pen.fillStyle = '#a79df5';
      pen.fillRect(x + (cell - s) / 2, y + (cell - s) / 2, s, s);
    }
    pen.globalAlpha = 1;
    count.style.top = `${top - high - 32}px`;
    put(count, 0, H * 0.2 * (1 - come) - H * 0.2 * go);
    seen(count, smooth(0.3, 1, come) * (1 - smooth(0, 0.7, go)));
  },
  // Lines that pass each other
  all(q, come, go, part) {
    all('ul', part.box).forEach((ul, n) => {
      const over = Math.max(0, this.rowsWide[n] - this.W);
      const t = clamp((q - 0.1) / 0.85);
      put(ul, -over * (n % 2 ? 1 - t : t) + (n % 2 ? -1 : 1) * this.W * (1 - come), 0);
      seen(ul, smooth(0.1, 0.8, come));
    });
  },
};

// Rows share the height as they weigh.
function stack(words, weights, gap) {
  const sum = weights.reduce((a, b) => a + b);
  const room = 1 - gap * (words.length - 1);
  let y = 0;
  words.forEach((word, n) => {
    const s = weights[n] / sum * room;
    word.style.setProperty('--y', y);
    word.style.setProperty('--s', s);
    y += s + gap;
  });
}

// Two songs as bars, with a strong one on every beat.
const BAR = 0.0325;
all('.lanes div').forEach((lane, song) => {
  let path = '';
  for (let n = 0; n < 160; n++) {
    const beat = n % 4 === 0;
    const h = beat ? 96 : (song ? 22 : 30) + 38 * random();
    path += `M${n * 10 + 2} ${50 - h / 2}h5v${h}h-5z`;
  }
  lane.innerHTML = `<svg viewBox="0 0 1600 100" preserveAspectRatio="none"><path d="${path.replace(/(\.\d)\d+/g, '$1')}"/></svg>`;
});

// Who moves with the keyboard gets to the scene of what has the focus.
$('stage').addEventListener('focusin', (e) => {
  const part = show.list.find((one) => one.box.contains(e.target));
  if (show.on && part && !part.box.classList.contains('near') && part.name !== 'hero') scrollTo(0, (part.from + part.long * 0.6) * show.H);
  if (show.on && part?.name === 'hero') scrollTo(0, 0);
});

// Scenes one below the other: the light changes where they meet.
function pageLook(high) {
  let now = LOOKS[scenes[0].dataset.field];
  for (const scene of scenes.slice(1)) {
    const box = scene.getBoundingClientRect();
    if (box.top >= high - 2) break;
    now = between(now, scene.classList.contains('see') ? see.now() : LOOKS[scene.classList.contains('remote') ? 'ripple' : scene.dataset.field], smooth(high * 0.95, high * 0.3, box.top));
    if (scene.classList.contains('desk')) page.disc = middle(record);
  }
  return now;
}

let light = null;
addEventListener('scroll', () => { dirty = true; }, { passive: true });
addEventListener('resize', () => show.size());
still.addEventListener('change', () => { light = null; show.set(); });
function frame(now) {
  requestAnimationFrame(frame);
  if (now - last < 11) return;
  const step = Math.min(0.1, (now - last) / 1000);
  last = now;
  if (show.on) clock += step;
  // Fewer pixels where the machine cannot keep up
  slow = mix(slow, step, 0.05);
  if (slow > 0.028 && page.sharp > 0.2) { page.sharp *= 0.75; slow = 0.016; }
  const high = innerHeight;
  if (dirty) document.querySelector('header').classList.toggle('first', scrollY < high * 0.6);
  see.turned = show.on ? Math.min(1, see.turned + step / 1.4) : 1;
  desk.step(step, high);
  if (show.on) {
    let aim = Math.min(show.at, scrollY / show.H) < show.long + 1.1 ? show.step(step) : LOOKS.deep;
    aim = between(aim, LOOKS.flow3, smooth(high * 0.95, high * 0.35, get.getBoundingClientRect().top));
    // However fast somebody scrolls, the light only changes softly
    light = light ? between(light, aim, 1 - Math.exp(-step * 4)) : aim;
    page.phase += step * 1.3;
    page.draw(light, clock);
  } else if (dirty || desk.busy) page.draw(pageLook(high), clock);
  dirty = false;
}

/* ---- Desk: a beat that can really be scratched ---- */

const BEAT = 0.5;
const LONG = 8;
const EFFECTS = ['Echo', 'Flanger', 'Gate', 'Loop', 'Reverse', 'Spin', 'Brake', 'Drop', 'Horn', 'Siren', 'Laser', 'Riser'];
const TOGGLES = ['Echo', 'Flanger', 'Gate', 'Loop', 'Reverse'];

const desk = {
  playing: false, on: {}, rate: 0, angle: 0, place: 0, sign: 1, grab: null, busy: false, pull: 0, rolled: 0, seen: false,
  async sound() {
    if (this.ctx) { this.ctx.resume(); return; }
    const Audio = window.AudioContext || window.webkitAudioContext;
    if (!Audio) return;
    const ctx = this.ctx = new Audio();
    const make = (kind, values = {}) => { const node = ctx[`create${kind}`](); for (const key in values) { if (node[key] instanceof AudioParam) node[key].value = values[key]; else node[key] = values[key]; } return node; };
    const n = this.nodes = {
      in: make('Gain', { gain: 0.8 }), filter: make('BiquadFilter', { type: 'lowpass', frequency: 20000, Q: 3 }), gate: make('Gain'), out: make('Gain', { gain: 0.7 }), limit: make('DynamicsCompressor'),
      late: ctx.createDelay(1), again: make('Gain', { gain: 0.55 }), echo: make('Gain', { gain: 0 }), bend: ctx.createDelay(0.05), sweep: make('Oscillator', { frequency: 0.35 }), depth: make('Gain', { gain: 0.003 }), flanger: make('Gain', { gain: 0 }),
    };
    n.late.delayTime.value = BEAT * 0.75;
    n.bend.delayTime.value = 0.0045;
    n.in.connect(n.filter).connect(n.gate).connect(n.out).connect(n.limit).connect(ctx.destination);
    n.gate.connect(n.echo).connect(n.late).connect(n.again).connect(n.late);
    n.late.connect(n.out);
    n.filter.connect(n.flanger).connect(n.bend).connect(n.gate);
    n.sweep.connect(n.depth).connect(n.bend.delayTime);
    n.sweep.start();
    const song = await beat(ctx.sampleRate);
    const back = ctx.createBuffer(1, song.length, song.sampleRate);
    back.copyToChannel(song.getChannelData(0).slice().reverse(), 0);
    this.songs = { 1: song, '-1': back };
    this.apply();
    this.run();
  },
  // Sound only goes forwards, so backwards is a second, turned recording.
  run() {
    if (!this.songs) return;
    this.source?.stop();
    const s = this.source = this.ctx.createBufferSource();
    s.buffer = this.songs[this.sign];
    s.loop = true;
    s.playbackRate.value = Math.abs(this.rate);
    const at = this.sign > 0 ? this.place : LONG - this.place;
    if (this.on.Loop) {
      s.loopStart = Math.floor(at / BEAT) * BEAT;
      s.loopEnd = s.loopStart + BEAT;
    }
    s.connect(this.nodes.in);
    s.start(0, ((at % LONG) + LONG) % LONG);
  },
  apply() {
    $('filter').style.setProperty('--v', $('filter').value);
    if (!this.nodes) return;
    const { echo, flanger, filter, gate } = this.nodes;
    const now = this.ctx.currentTime;
    echo.gain.setTargetAtTime(this.on.Echo ? 0.6 : 0, now, 0.02);
    flanger.gain.setTargetAtTime(this.on.Flanger ? 0.9 : 0, now, 0.02);
    if (!this.on.Gate) gate.gain.setTargetAtTime(1, now, 0.01);
    const v = +$('filter').value;
    filter.type = v > 0.02 ? 'highpass' : 'lowpass';
    filter.frequency.setTargetAtTime(v > 0.02 ? 60 * 90 ** v : 20000 * 150 ** Math.min(0, v), now, 0.02);
  },
  play(on) {
    this.playing = on;
    $('beat').innerHTML = icon(on ? 'pause' : 'play');
    $('beat').setAttribute('aria-label', on ? 'Pause the beat' : 'Play a beat');
    if (on) this.sound();
  },
  pad(name, button) {
    this.sound();
    button.classList.add('hit');
    setTimeout(() => button.classList.remove('hit'), 160);
    if (TOGGLES.includes(name)) {
      this.on[name] = !this.on[name];
      button.setAttribute('aria-pressed', this.on[name]);
      if (!this.playing) this.play(true);
      this.apply();
      if (name === 'Loop') this.run();
    } else if (name === 'Spin') { if (!this.playing) this.play(true); this.rate = -5; this.held = 0.5; }
    else if (name === 'Brake') { this.play(false); this.soft = 1.6; }
    else if (this.ctx) sample(this.ctx, this.nodes.out, name);
  },
  step(step, high) {
    const box = $('record').getBoundingClientRect();
    const seen = show.on ? this.seen : box.top < high && box.bottom > 0;
    // The beat ends with its scene
    if (this.playing && !seen) this.play(false);
    const alive = this.playing || this.grab || Math.abs(this.rate) > 0.005;
    this.busy = seen && alive;
    if (!seen && !alive) return;
    this.held = Math.max(0, (this.held || 0) - step);
    if (this.grab) {
      // As fast as the hand, 33 turns a minute being normal
      const speed = this.pull / Math.max(step, 0.008) / 3.49;
      this.pull = 0;
      this.rate = mix(this.rate, clamp(speed, -8, 8), 0.5);
      this.angle = this.grab.angle;
    } else {
      const aim = this.playing ? (this.on.Reverse ? -1 : 1) : 0;
      if (!this.held) this.rate = mix(this.rate, aim, 1 - Math.exp(-step * (this.soft && !this.playing ? 2.2 : 9)));
      if (this.playing) this.soft = 0;
      if (!still.matches) this.angle += this.rate * 3.49 * step;
    }
    this.place = ((this.place + this.rate * step) % LONG + LONG) % LONG;
    if (this.songs) {
      const sign = this.rate < 0 ? -1 : 1;
      if (sign !== this.sign) { this.sign = sign; this.run(); }
      this.source.playbackRate.value = Math.abs(this.rate) < 0.01 ? 0 : Math.abs(this.rate);
      if (this.on.Gate) this.nodes.gate.gain.setTargetAtTime(this.place % 0.25 < 0.125 ? 1 : 0.05, this.ctx.currentTime, 0.004);
    }
    $('disc').style.transform = `rotate(${this.angle + this.rolled}rad)`;
    if (seen && !still.matches) page.phase += this.rate * step * 5;
  },
};

// Eight seconds of a made-up song.
async function beat(rate) {
  const c = new OfflineAudioContext(1, rate * LONG, rate);
  const out = c.createGain();
  out.gain.value = 0.8;
  out.connect(c.destination);
  const noise = noiseOf(c);
  const hit = (at, long, loud, high) => {
    const s = new AudioBufferSourceNode(c, { buffer: noise });
    const f = new BiquadFilterNode(c, { type: high > 4000 ? 'highpass' : 'bandpass', frequency: high });
    const g = new GainNode(c, { gain: loud });
    g.gain.setValueAtTime(loud, at);
    g.gain.exponentialRampToValueAtTime(0.001, at + long);
    s.connect(f).connect(g).connect(out);
    s.start(at, at % 0.7, long);
  };
  const tone = (kind, from, to, at, long, loud, cut) => {
    const o = new OscillatorNode(c, { type: kind, frequency: from });
    const f = new BiquadFilterNode(c, { frequency: cut, Q: 4 });
    const g = new GainNode(c, { gain: 0 });
    o.frequency.setValueAtTime(from, at);
    o.frequency.exponentialRampToValueAtTime(to, at + Math.min(long, 0.12));
    g.gain.setValueAtTime(0.0001, at);
    g.gain.linearRampToValueAtTime(loud, at + 0.004);
    g.gain.exponentialRampToValueAtTime(0.001, at + long);
    o.connect(f).connect(g).connect(out);
    o.start(at);
    o.stop(at + long);
  };
  const roots = [55, 43.65, 65.41, 49];
  for (let n = 0; n < LONG / 0.125; n++) {
    const at = n * 0.125;
    const root = roots[Math.floor(n / 16)];
    if (n % 4 === 0) tone('sine', 150, 46, at, 0.32, 0.95, 4000);
    if (n % 8 === 4) hit(at, 0.17, 0.5, 1700);
    if (n % 4 === 2) hit(at, 0.09, 0.22, 8000);
    if (n % 2) hit(at, 0.03, 0.1, 9000);
    if ([2, 3, 6, 10, 11, 14].includes(n % 16)) tone('sawtooth', root, root, at, 0.2, 0.42, 420);
    if ([0, 3, 6, 11].includes(n % 16)) for (const up of [4, 4.76, 6]) tone('square', root * up, root * up, at, 0.24, 0.07, 1500);
  }
  return c.startRendering();
}
function noiseOf(c) {
  const buffer = c.createBuffer(1, c.sampleRate, c.sampleRate);
  const data = buffer.getChannelData(0);
  for (let n = 0; n < data.length; n++) data[n] = Math.random() * 2 - 1;
  return buffer;
}
function sample(c, out, name) {
  const at = c.currentTime;
  const g = new GainNode(c, { gain: 0 });
  g.connect(out);
  const voice = (kind, points) => {
    const o = new OscillatorNode(c, { type: kind, frequency: points[0][1] });
    points.forEach(([t, hz], n) => (n ? o.frequency.exponentialRampToValueAtTime(hz, at + t) : o.frequency.setValueAtTime(hz, at)));
    o.connect(g);
    o.start(at);
    o.stop(at + 1.6);
  };
  const loud = (...points) => points.forEach(([t, v]) => g.gain.linearRampToValueAtTime(v, at + t));
  g.gain.setValueAtTime(0, at);
  if (name === 'Horn') { [349, 440, 523, 698].forEach((hz) => voice('sawtooth', [[0, hz], [0.9, hz * 0.97]])); loud([0.01, 0.11], [0.12, 0.11], [0.15, 0], [0.18, 0.11], [0.29, 0.11], [0.32, 0], [0.35, 0.11], [0.95, 0.09], [1.1, 0]); }
  if (name === 'Siren') { voice('triangle', [[0, 500], [0.35, 1100], [0.7, 500], [1.05, 1100], [1.4, 500]]); loud([0.05, 0.3], [1.2, 0.25], [1.5, 0]); }
  if (name === 'Laser') { voice('square', [[0, 2400], [0.28, 90]]); loud([0.005, 0.16], [0.2, 0.1], [0.3, 0]); }
  if (name === 'Drop') { voice('sine', [[0, 190], [1.4, 30]]); loud([0.01, 0.9], [0.9, 0.6], [1.5, 0]); }
  if (name === 'Riser') {
    const s = new AudioBufferSourceNode(c, { buffer: noiseOf(c), loop: true });
    const f = new BiquadFilterNode(c, { type: 'bandpass', frequency: 300, Q: 3 });
    f.frequency.setValueAtTime(300, at);
    f.frequency.exponentialRampToValueAtTime(7000, at + 1.4);
    s.connect(f).connect(g);
    s.start(at);
    s.stop(at + 1.6);
    loud([1.35, 0.5], [1.5, 0]);
  }
}

$('pads').innerHTML = EFFECTS.map((name) => `<button${TOGGLES.includes(name) ? ' aria-pressed="false"' : ''}>${name}</button>`).join('');
all('#pads button').forEach((one) => { one.onclick = () => desk.pad(one.textContent, one); });
$('beat').onclick = () => desk.play(!desk.playing);
$('filter').oninput = () => { desk.sound(); desk.apply(); };
$('filter').ondblclick = () => { $('filter').value = 0; desk.apply(); };

const record = $('record');
const angleOf = (e) => { const b = record.getBoundingClientRect(); return Math.atan2(e.clientY - b.top - b.height / 2, e.clientX - b.left - b.width / 2); };
record.tabIndex = 0;
record.setAttribute('role', 'button');
record.setAttribute('aria-label', 'Record. Left and right arrow scratch, Enter plays.');
record.onpointerdown = (e) => { record.setPointerCapture(e.pointerId); desk.grab = { angle: desk.angle, last: angleOf(e) }; desk.sound(); };
record.onpointermove = (e) => {
  if (!desk.grab) return;
  const now = angleOf(e);
  const by = Math.atan2(Math.sin(now - desk.grab.last), Math.cos(now - desk.grab.last));
  desk.grab.last = now;
  desk.grab.angle += by;
  desk.pull += by;
};
record.onpointerup = record.onpointercancel = () => { desk.grab = null; };
record.onkeydown = (e) => {
  const by = { ArrowRight: 3, ArrowLeft: -3 }[e.key];
  if (by) { desk.sound(); desk.rate = by; desk.held = 0.12; }
  else if (e.key === 'Enter' || e.key === ' ') desk.play(!desk.playing);
  else return;
  e.preventDefault();
};

/* ---- The newest files ---- */

// Without an answer the links stay on the page with all releases.
fetch('https://gitlab.com/api/v4/projects/lsdevteam%2Fspotiplayer/releases/permalink/latest', { credentials: 'omit' })
  .then((answer) => (answer.ok ? answer.json() : Promise.reject()))
  .then((release) => {
    all('[data-file]').forEach((a) => {
      const url = release.assets.links.find((link) => link.name === a.dataset.file)?.direct_asset_url;
      if (url?.startsWith('https://gitlab.com/')) a.href = url;
    });
    if (/^v[\d.]+$/.test(release.tag_name)) $('version').textContent = `Version ${release.tag_name.slice(1)}`;
  })
  .catch(() => {});

if (document.fonts) document.fonts.ready.then(() => show.size());
show.set();
requestAnimationFrame(frame);
