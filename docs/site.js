'use strict';
const $ = (id) => document.getElementById(id);
const all = (what, where = document) => [...where.querySelectorAll(what)];
const icon = (name) => `<i style="--i:url(icons/${name}.svg)"></i>`;
const still = matchMedia('(prefers-reduced-motion: reduce)');
const clamp = (v, from = 0, to = 1) => Math.min(to, Math.max(from, v));
const smooth = (from, to, v) => { const t = clamp((v - from) / (to - from)); return t * t * (3 - 2 * t); };
const mix = (a, b, t) => a + (b - a) * t;
document.documentElement.classList.add('js');

/* ---- Light: a brightness for every point, turned into colours ----
   Every scene is a dark shape, known by the distance to its edge, and the light flows around it.
   Between two scenes one shape becomes the other. */

const MOST = 12;
const LAYER = [768, 224];
const PAD = 70;
const SHADER = `#version 300 es
precision highp float;
precision highp sampler2DArray;
uniform vec2 size; uniform float time, scale, phase, morph, swell, soft, down;
uniform float flow, ripple, rings, base, wave, fall, cut, lift, gain, foot, head, turn, angle;
uniform vec3 ramp[6]; uniform vec3 hub;
uniform int kind[2], count[2]; uniform vec4 box[${MOST * 2}], info[${MOST * 2}], more[2], area[3]; uniform float join[2];
uniform sampler2DArray words; uniform vec4 spots[2]; uniform float spot;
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
  float w = .5 + .5 * cos(far * 19. - time * .8);
  float fan = x / max(.12, 1.05 - away * 1.15);
  return w * exp(-away * 2.2) * exp(-fan * fan * 1.5) * 1.35 * smoothstep(.78, .3, away);
}
vec3 shade(float v){
  float at = clamp(v, 0., 1.) * 5.;
  vec3 c = ramp[0];
  for (int i = 0; i < 5; i++) c = mix(c, ramp[i + 1], smoothstep(0., 1., at - float(i)));
  return c;
}
float melt(float a, float b, float k){
  float h = max(k - abs(a - b), 0.) / max(k, .001);
  return min(a, b) - h * h * k * .25;
}
// Letters as distances that were worked out before, stretched like the letters
float letters(vec2 p, vec4 r, vec4 it){
  vec2 pull = r.zw / it.yz;
  vec2 at = (p - r.xy) / pull + ${PAD}.;
  vec2 whole = it.yz + ${PAD * 2}.;
  vec2 room = vec2(${LAYER});
  float unit = max(whole.x / room.x, whole.y / room.y);
  vec2 safe = clamp(at, vec2(unit * 2.5), whole - unit * 2.5);
  vec4 t = texture(words, vec3(safe / unit / room, it.x));
  // On the way to another shape letters get as soft as wax
  float melting = smoothstep(0., .3, morph) * smoothstep(1., .7, morph);
  return mix(t.r, t.a, melting) / mix(max(length(t.gb / pull), .8 / max(pull.x, pull.y)), 1. / sqrt(pull.x * pull.y), melting) + length((at - safe) * pull);
}
float hash(vec2 p){ return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
// The outline of a song, with a strong beat every four
float song(float x){
  return .1 + .9 * pow(.5 + .5 * cos(x * 6.2832), 2.) * (.42 + .58 * pow(.5 + .5 * cos(x * 1.5708), 2.));
}
float shape(int s, vec2 p, out float strong){
  int from = s * ${MOST};
  float d = 1e4;
  float sum = 1e-4, all = 0.;
  if (kind[s] < 2) {
    for (int i = from; i < from + count[s]; i++) {
      vec4 r = box[i], it = info[i];
      float e;
      if (kind[s] == 0) e = letters(p, r, it);
      else {
        vec2 q = abs(p - r.xy - r.zw * .5) - r.zw * .5 + it.x;
        e = length(max(q, 0.)) + min(max(q.x, q.y), 0.) - it.x;
      }
      float w = exp(-clamp(e, 0., 900.) / 45.) + 1e-5;
      sum += w;
      all += w * it.w;
      d = join[s] > 0. ? melt(d, e, join[s]) : min(d, e);
    }
    strong = all / sum;
    return d;
  }
  strong = 1.;
  vec4 e = more[s];
  if (kind[s] == 2) {
    // Many records: middle of one, their distance, and how different they are
    vec2 q = (p - e.xy) / e.z;
    float row = floor(q.y / .88 + .5);
    for (float j = -1.; j < 2.; j++) {
      float y = row + j;
      float half_ = mod(abs(y), 2.) * .5;
      float near = floor(q.x - half_ + .5);
      for (float i = -1.; i < 2.; i++) {
        vec2 id = vec2(near + i, y);
        float big = id == vec2(0.) ? 1. : 1. - e.w * hash(id);
        d = melt(d, length(q - vec2(id.x + half_, id.y * .88)) / big - ${(0.46 * 0.32).toFixed(4)}, join[s]);
      }
    }
    return d * e.z;
  }
  // Two songs as waves
  for (int i = 0; i < 2; i++) {
    vec4 r = box[from + i], it = info[from + i];
    float x = (p.x - it.x) / it.y;
    float high = song(x) * r.w;
    float slope = (song(x + .04) - song(x - .04)) * r.w / (.08 * it.y);
    float far = abs(p.y - r.y) - high;
    far /= sqrt(1. + slope * slope * .7 * exp(-max(far, 0.) / 40.));
    float w = exp(-clamp(far, 0., 900.) / 45.) + 1e-5;
    sum += w;
    all += w * it.w;
    d = min(d, far);
  }
  strong = all / sum;
  return d;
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
  vec2 at = p / scale - vec2(0., down);
  float strong = 1., d = 1e4;
  // Both shapes are looked at in the room between them
  vec2 own = (at - area[2].xy) / area[2].zw;
  if (morph < 1.) d = shape(0, area[0].xy + own * area[0].zw, strong);
  if (morph > 0.) {
    float other = 1., e = shape(1, area[1].xy + own * area[1].zw, other);
    vec2 a = area[2].zw / area[0].zw, b = area[2].zw / area[1].zw;
    d *= sqrt(a.x * a.y);
    e *= sqrt(b.x * b.y);
    d = morph < 1. ? mix(max(d, -90. * soft), max(e, -90. * soft), morph) - morph * (1. - morph) * swell * soft : e;
    strong = mix(strong, other, morph);
  }
  float out_ = max(d, 0.);
  float ring = mix(base, 1., .5 + .5 * cos(out_ * 6.2832 / wave - phase)) * exp(-out_ / fall);
  if (turn > 0.) {
    vec2 q = at - hub.xy;
    float c = cos(angle), s = sin(angle);
    q = vec2(q.x * c + q.y * s, q.y * c - q.x * s);
    float far = length(q);
    // One side is brighter, and a dark line runs outwards
    ring *= mix(1., .62 + .38 * q.x / max(far, 1.), turn);
    ring *= 1. - turn * step(0., q.x) * smoothstep(hub.z * .034, hub.z * .018, abs(q.y));
  }
  v += rings * strong * ring;
  if (cut > 0.) v *= 1. - smoothstep(.8, 1., d * cut);
  v *= gain;
  v *= mix(1., smoothstep(0., .2, (size.y - p.y) / size.y - foot), step(.001, foot));
  v *= mix(1., smoothstep(-.02, .16, p.y / size.y), head);
  // The light rises at the edge of the shape, and inside it is dark
  float near = lift * strong * .9 * (1. - smoothstep(0., 58. * soft, d));
  v = max(v, near) + .3 * min(v, near);
  v *= smoothstep(-1., 13. * soft, d);
  // The same touch in the phone and on the screen
  if (spot > 0.) for (int i = 0; i < 2; i++) {
    float far = length(at - spots[i].xy) / spots[i].z;
    v = max(v, spot * spots[i].w * (.62 + .38 * cos(far * 8. - phase)) * exp(-far * far * 1.6) * smoothstep(-3., -22., d));
  }
  color = vec4(shade(v), 1.);
}`;

const RAMPS = [
  ['#121212', '#b8504f', '#12d870', '#4f8bff', '#a8f4fb', '#b3c4ff'],
  ['#121212', '#5a45d6', '#7db4e8', '#5f8a00', '#b9e8b0', '#e4fff2'],
].map((ramp) => ramp.flatMap((c) => [1, 3, 5].map((n) => parseInt(c.slice(n, n + 2), 16) / 255)));

const look = (ramp, values) => ({ flow: 0, ripple: 0, rings: 0, base: 0, wave: 170, fall: 130, cut: 0, lift: 0, turn: 0, gain: 1, foot: 0, head: 0, ...values, ramp: RAMPS[ramp] });
const LOOKS = {
  flow: look(0, { flow: 1, lift: 1, foot: 0.12 }),
  flow2: look(0, { flow: 1, lift: 1, foot: 0.16 }),
  flow3: look(0, { flow: 1, lift: 1, foot: 0.3 }),
  quiet: look(1, { rings: 0.95, foot: 0.13 }),
  still: look(1, { ripple: 0.9, foot: 0.22 }),
};
function between(a, b, t) {
  if (t <= 0) return a;
  if (t >= 1) return b;
  const c = {};
  for (const key in a) c[key] = key === 'ramp' ? a.ramp.map((v, n) => mix(v, b.ramp[n], t)) : mix(a[key], b[key], t);
  return c;
}

// Distances to the edge along one line, squared (Felzenszwalb and Huttenlocher)
function sweep(f, from, by, n, g, v, z) {
  for (let q = 0; q < n; q++) g[q] = f[from + q * by];
  let k = 0;
  v[0] = 0; z[0] = -1e20; z[1] = 1e20;
  for (let q = 1; q < n; q++) {
    let s;
    do { const r = v[k]; s = (g[q] - g[r] + q * q - r * r) / (q - r) / 2; } while (s <= z[k] && --k > -1);
    k++;
    v[k] = q; z[k] = s; z[k + 1] = 1e20;
  }
  k = 0;
  for (let q = 0; q < n; q++) {
    while (z[k + 1] < q) k++;
    const r = v[k];
    f[from + q * by] = g[r] + (q - r) * (q - r);
  }
}
// The mean of a square around every point
function blur(from, w, h, r) {
  let f = from;
  for (const [lines, n, by, next] of [[h, w, 1, w], [w, h, w, 1]]) {
    const to = new Float32Array(f.length);
    for (let l = 0; l < lines; l++) {
      const at = (k) => f[l * next + Math.min(n - 1, Math.max(0, k)) * by];
      let sum = 0;
      for (let k = -r; k <= r; k++) sum += at(k);
      for (let k = 0; k < n; k++) { to[l * next + k * by] = sum / (2 * r + 1); sum += at(k + r + 1) - at(k - r); }
    }
    f = to;
  }
  return f;
}
// What draw() paints in a room of wide x high, as the ink of every point
function paint(wide, high, draw) {
  const unit = Math.max((wide + PAD * 2) / LAYER[0], (high + PAD * 2) / LAYER[1]);
  const w = Math.min(LAYER[0], Math.ceil((wide + PAD * 2) / unit));
  const h = Math.min(LAYER[1], Math.ceil((high + PAD * 2) / unit));
  const c = paint.c ??= Object.assign(document.createElement('canvas'), { width: LAYER[0], height: LAYER[1] });
  const g = c.getContext('2d', { willReadFrequently: true });
  g.setTransform(1, 0, 0, 1, 0, 0);
  g.clearRect(0, 0, ...LAYER);
  g.setTransform(1 / unit, 0, 0, 1 / unit, PAD / unit, PAD / unit);
  draw(g);
  const all = g.getImageData(0, 0, w, h).data;
  const ink = new Uint8Array(w * h);
  for (let i = 0; i < ink.length; i++) ink[i] = all[i * 4 + 3];
  return { w, h, unit, ink };
}
// The distance to the edge for every point, its direction, and the same distance as soft as wax
function distances({ w, h, unit, ink }) {
  const n = w * h;
  const out = new Float32Array(n);
  const inside = new Float32Array(n);
  for (let i = 0; i < n; i++) {
    const a = ink[i] / 255;
    out[i] = a >= 1 ? 0 : a <= 0 ? 1e10 : Math.max(0, 0.5 - a) ** 2;
    inside[i] = a <= 0 ? 0 : a >= 1 ? 1e10 : Math.max(0, a - 0.5) ** 2;
  }
  const room = [new Float64Array(w), new Int32Array(w), new Float64Array(w + 1)];
  for (const f of [out, inside]) {
    for (let x = 0; x < w; x++) sweep(f, x, w, h, ...room);
    for (let y = 0; y < h; y++) sweep(f, y * w, 1, w, ...room);
  }
  for (let i = 0; i < n; i++) out[i] = (Math.sqrt(out[i]) - Math.sqrt(inside[i])) * unit;
  // Soft, so that no creases show in the light
  for (const [by, times] of [[1, 3], [w, 3]]) for (let k = 0; k < times; k++) {
    inside.set(out);
    for (let i = by; i < n - by; i++) { const x = i % w; if (by > 1 || (x && x < w - 1)) out[i] = (inside[i - by] + inside[i] * 2 + inside[i + by]) / 4; }
  }
  const wax = blur(blur(out, w, h, Math.round(16 / unit) + 1), w, h, Math.round(16 / unit) + 1);
  const data = new Float32Array(n * 4);
  for (let y = 1; y < h - 1; y++) for (let x = 1; x < w - 1; x++) {
    const i = y * w + x;
    data[i * 4] = out[i];
    data[i * 4 + 1] = (out[i + 1] - out[i - 1]) / unit / 2;
    data[i * 4 + 2] = (out[i + w] - out[i - w]) / unit / 2;
    data[i * 4 + 3] = wax[i];
  }
  return data;
}
// It is worked out beside the page, so that nothing stops
let helper = null;
try {
  helper = new Worker(URL.createObjectURL(new Blob([`${sweep}${blur}${distances}onmessage = ({ data }) => { const done = distances(data); postMessage([data.key, data.wide, data.high, data.w, data.h, done], [done.buffer]); };`], { type: 'text/javascript' })));
  helper.onmessage = ({ data: [key, wide, high, w, h, done] }) => {
    const ink = page.inks.find((one) => one.key === key);
    if (ink && !ink.done && ink.wide === wide && ink.high === high) page.keep(ink, w, h, done);
  };
  helper.onerror = () => { helper = null; page.inks.forEach((ink) => { ink.sent = false; }); };
} catch { helper = null; }

// A shape for the shader
class Shape {
  constructor() { this.box = new Float32Array(MOST * 4); this.info = new Float32Array(MOST * 4); this.more = new Float32Array(4); this.area = new Float32Array(4); }
  begin(kind, x, y, w, h, join = 0) { this.kind = kind; this.count = 0; this.join = join; this.area.set([x, y, w, h]); return this; }
  add(x, y, w, h, a = 0, b = 0, c = 0, strong = 1) {
    const n = this.count++ * 4;
    const { box, info } = this;
    box[n] = x; box[n + 1] = y; box[n + 2] = w; box[n + 3] = h;
    info[n] = a; info[n + 1] = b; info[n + 2] = c; info[n + 3] = strong;
  }
  word(ink, x, y, w, h, strong = 1) { if (h > 2 && w > 2) this.add(x, y, w, h, ink.layer, ink.wide, ink.high, strong); }
}

class Light {
  constructor(canvas, sharp) {
    this.canvas = canvas;
    this.sharp = sharp;
    this.inks = [];
    this.shapes = [new Shape(), new Shape()];
    this.room = new Float32Array(12);
    this.hub = [0, 0, 1];
    this.spots = new Float32Array(8);
    this.spot = 0;
    this.angle = 0;
    this.swell = 40;
    this.phase = 0;
    canvas.addEventListener('webglcontextlost', (e) => { e.preventDefault(); this.gl = null; lit(); });
    canvas.addEventListener('webglcontextrestored', () => { this.begin(); lit(); });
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
    gl.bindTexture(gl.TEXTURE_2D_ARRAY, gl.createTexture());
    gl.texStorage3D(gl.TEXTURE_2D_ARRAY, 1, gl.RGBA16F, ...LAYER, 22);
    for (const name of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D_ARRAY, name, gl.LINEAR);
    for (const name of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D_ARRAY, name, gl.CLAMP_TO_EDGE);
    this.places = {};
    this.at = (name) => (this.places[name] ??= gl.getUniformLocation(program, name));
    this.inks.forEach((ink) => { ink.done = ink.sent = false; });
    this.gl = gl;
  }
  // Letters get their place at once and their distances when there is time
  ink(key, wide, high, draw) {
    let ink = this.inks.find((one) => one.key === key);
    if (!ink) { ink = { key, layer: this.inks.length }; this.inks.push(ink); }
    if (ink.wide !== wide || ink.high !== high) Object.assign(ink, { wide, high, draw, done: false, sent: false });
    return ink;
  }
  prepare(needed) {
    const ink = needed || this.inks.find((one) => !one.done && !one.sent);
    if (!ink || !this.gl) return false;
    const picture = paint(ink.wide, ink.high, ink.draw);
    if (helper && !needed) { ink.sent = true; helper.postMessage({ key: ink.key, wide: ink.wide, high: ink.high, ...picture }); return true; }
    this.keep(ink, picture.w, picture.h, distances(picture));
    return true;
  }
  keep(ink, w, h, data) {
    const { gl } = this;
    if (!gl) { ink.sent = false; return; }
    gl.texSubImage3D(gl.TEXTURE_2D_ARRAY, 0, 0, 0, ink.layer, w, h, 1, gl.RGBA, gl.FLOAT, data);
    ink.done = true;
    dirty = true;
  }
  // Letters of the shapes that are shown now
  needed() {
    for (const one of this.shapes) if (one.kind === 0) for (let n = 0; n < one.count; n++) if (!this.inks[one.info[n * 4]].done) return this.inks[one.info[n * 4]];
    return null;
  }
  draw(now, time, morph = 0, down = 0) {
    const { gl, canvas, shapes, room } = this;
    if (!gl) return;
    const size = [Math.round(this.wide * this.sharp), Math.round(this.high * this.sharp)];
    if (canvas.width !== size[0] || canvas.height !== size[1]) [canvas.width, canvas.height] = size;
    gl.viewport(0, 0, ...size);
    gl.uniform2f(this.at('size'), ...size);
    gl.uniform1f(this.at('scale'), this.sharp);
    gl.uniform1f(this.at('time'), time);
    gl.uniform1f(this.at('phase'), this.phase);
    gl.uniform1f(this.at('morph'), morph);
    gl.uniform1f(this.at('down'), down);
    gl.uniform1f(this.at('swell'), this.swell);
    gl.uniform1f(this.at('soft'), clamp(this.wide / 1000, 0.5, 1));
    gl.uniform1f(this.at('angle'), this.angle);
    gl.uniform3f(this.at('hub'), ...this.hub);
    gl.uniform4fv(this.at('spots'), this.spots);
    gl.uniform1f(this.at('spot'), this.spot);
    room.set(shapes[0].area, 0);
    room.set(shapes[1].area, 4);
    for (let n = 0; n < 4; n++) room[8 + n] = mix(shapes[0].area[n], shapes[morph ? 1 : 0].area[n], morph);
    gl.uniform4fv(this.at('area'), room);
    gl.uniform1iv(this.at('kind'), [shapes[0].kind, shapes[1].kind ?? 1]);
    gl.uniform1iv(this.at('count'), [shapes[0].count, shapes[1].count ?? 0]);
    gl.uniform1fv(this.at('join'), [shapes[0].join, shapes[1].join ?? 0]);
    shapes.forEach((one, n) => {
      gl.uniform4fv(this.at(`box[${n * MOST}]`), one.box);
      gl.uniform4fv(this.at(`info[${n * MOST}]`), one.info);
      gl.uniform4fv(this.at(`more[${n}]`), one.more);
    });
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

const scenes = all('[data-field]');
const record = $('record');

// Giant letters and lines of text, as something to draw
function inkOfWord(word, wide, high) {
  const d = word.firstElementChild.getAttribute('d');
  const box = word.viewBox.baseVal;
  return page.ink(d, Math.round(wide), Math.round(high), (g) => { g.scale(wide / box.width, high / box.height); g.translate(-box.x, -box.y); g.fill(new Path2D(d)); });
}
function inkOfText(key, one) {
  const room = one.getBoundingClientRect();
  const style = getComputedStyle(one);
  const chars = [];
  const walk = document.createTreeWalker(one, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  for (let node; (node = walk.nextNode());) for (let n = 0; n < node.length; n++) {
    if (!node.data[n].trim()) continue;
    range.setStart(node, n);
    range.setEnd(node, n + 1);
    const b = range.getBoundingClientRect();
    chars.push([node.data[n], b.left - room.left, b.top - room.top + b.height / 2]);
  }
  const pictures = all('img', one).map((img) => { const b = img.getBoundingClientRect(); return [b.left - room.left, b.top - room.top, b.width]; });
  const font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
  return page.ink(key, one.scrollWidth, room.height, (g) => {
    g.font = font;
    const m = g.measureText('H');
    const drop = (m.fontBoundingBoxAscent - m.fontBoundingBoxDescent) / 2;
    for (const [c, x, y] of chars) g.fillText(c, x, y + drop);
    for (const [x, y, side] of pictures) { g.beginPath(); g.roundRect(x, y, side, side, side * 0.25); g.fill(); }
  });
}

/* ---- The code that becomes votes ---- */

const bits = $('bits');
const pen = bits.getContext('2d');
let seed = 7;
const random = () => { seed = (seed * 16807) % 2147483647; return seed / 2147483647; };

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

/* ---- The story of the page: a scene rests, then its shape becomes the next one ---- */

const ease = smooth;
const mod = (a, b) => ((a % b) + b) % b;
const see = { from: LOOKS.flow, at: 0, turned: 1, all: [LOOKS.flow, look(1, { flow: 1, lift: 1, foot: 0.2 }), look(0, { ripple: 1, flow: 0.45, lift: 1, foot: 0.12 })] };
$('effect').onclick = () => { see.from = see.now(); see.at = (see.at + 1) % see.all.length; see.turned = 0; dirty = true; };
see.now = () => between(see.from, see.all[see.at], smooth(0, 1, see.turned));
// Styles are only written when they change
const style = (one, name, v) => { const had = one.had ??= {}; if (had[name] !== v) one.style[name] = had[name] = v; };
const seen = (one, v) => { style(one, 'opacity', v.toFixed(3)); };
const move = (one, x, y) => style(one, 'transform', `translate(${x.toFixed(1)}px,${y.toFixed(1)}px)`);
// How much a shape grows together on its way to the next one
const SWELL = { screens: 95, stats: 60, slow: 50, all: 45, lyrics: 45 };
const MONTHS = [0.55, 0.42, 0.7, 0.5, 0.82, 0.64, 1, 0.76, 0.48, 0.6, 0.86, 0.72];

const show = {
  on: false, at: 0, W: 1, H: 1, tall: false, clear: true,
  // The name of a scene, how many screens it rests and how many it takes to become the next
  parts: [['hero', 0.9, 0.9], ['screens', 1, 0.9], ['lyrics', 1.3, 0.9], ['see', 1.4, 0.9], ['desk', 1.1, 0.9], ['remote', 1.1, 0.9], ['slow', 1.1, 0.9], ['mix', 1.1, 0.9], ['vote', 1.8, 0.9], ['time', 1.1, 0.9], ['stats', 1.1, 0.9], ['all', 1.2, 0.9], ['get', 0.3, 0]],
  set() {
    const on = !still.matches;
    document.documentElement.classList.toggle('moving', on);
    if (!this.list) {
      let from = 0;
      this.list = this.parts.map(([name, rest, way]) => {
        const box = all(`.scene.${name}`)[0];
        const part = { name, rest, way, from, box, say: all('.say', box)[0], words: all('.word', box) };
        from += rest + way;
        return part;
      });
      this.long = from;
      this.part = Object.fromEntries(this.list.map((part) => [part.name, part]));
    }
    if (this.on && !on) all('#stage [style]').forEach((one) => { one.had = null; for (const name of ['transform', 'opacity', 'pointerEvents', 'height']) one.style[name] = ''; });
    this.on = on;
    this.list.forEach((part) => { part.active = undefined; });
    $('show').style.height = on ? `calc(var(--tall)*${(this.long + 1).toFixed(2)})` : '';
    this.size();
    dirty = true;
  },
  // Everything that has to be measured is measured here, and not while the page moves
  size() {
    this.W = $('stage').clientWidth;
    this.H = this.on ? $('stage').clientHeight : innerHeight;
    this.tall = this.W <= this.H;
    this.fine = clamp(Math.min(this.W, this.H * 0.9) / 600, 0.55, 1);
    page.wide = page.canvas.clientWidth;
    page.high = page.canvas.clientHeight;
    const sharp = Math.min(2, devicePixelRatio || 1);
    const room = [Math.round(this.W * sharp), Math.round(this.H * sharp)];
    if (bits.width !== room[0] || bits.height !== room[1]) {
      [bits.width, bits.height] = room;
      pen.setTransform(sharp, 0, 0, sharp, 0, 0);
    }
    dirty = true;
    // Drawn as large as they get
    const most = { hero: 0.6, slow: 0.8, time: 0.24, get: this.tall ? 0.5 : 1 };
    for (const part of this.list) {
      const rows = all('.rows, .see .big', part.box).find((one) => one.offsetHeight);
      if (rows) all('.word', rows).forEach((word) => {
        const b = this.on ? null : word.getBoundingClientRect();
        word.ink = inkOfWord(word, b ? b.width : rows.offsetWidth, b ? b.height : rows.offsetHeight * (most[part.name] ?? 1));
      });
    }
    if (!this.on) return;
    const stage = $('stage').getBoundingClientRect();
    const of = (one) => { const b = one.getBoundingClientRect(); return { x: b.left - stage.left, y: b.top - stage.top, w: b.width, h: b.height }; };
    for (const part of this.list) {
      if (part.say) part.floor = part.say.offsetTop;
      const rows = all('.rows, .see .big', part.box).find((one) => one.offsetHeight);
      if (rows) { part.room = of(rows); part.shown = all('.word', rows); }
    }
    this.side = this.part.lyrics.say.offsetLeft;
    const { lyrics, all: list, desk: deck } = this.part;
    lyrics.lines = all('.sung p');
    lyrics.high = lyrics.lines[0].offsetHeight;
    lyrics.inks = lyrics.lines.map((p, n) => inkOfText(`sung${n}`, p));
    lyrics.spans = lyrics.lines.map((p) => all('span', p));
    list.rows = all('ul', list.box);
    list.rows.forEach((ul) => { ul.had = null; ul.style.transform = ''; });
    list.places = list.rows.map(of);
    list.inks = list.rows.map((ul, n) => inkOfText(`all${n}`, ul));
    deck.round = of(record);
    this.count = all('.count')[0];
    this.countHigh = this.count.offsetHeight;
    this.countAt = this.count.offsetTop;
  },
  // Letters: the drawing on the page and the shape in the light have the same place
  word(shape, part, word, x, y, w, h, strong = 1) {
    const { room } = part;
    shape.word(word.ink, x, y, w, h, strong);
    style(word, 'transform', `translate(${(x - room.x).toFixed(2)}px,${(y - room.y).toFixed(2)}px) scale(${(w / room.w).toFixed(5)},${Math.max(0.0001, h / room.h).toFixed(5)})`);
  },
  rows(shape, part, weights, gap) {
    const { x, y, w, h } = part.room;
    const sum = weights.reduce((a, b) => a + b);
    const room = 1 - gap * (weights.length - 1);
    let at = 0;
    shape.begin(0, x, y, w, h);
    part.shown.forEach((word, n) => {
      const s = weights[n] / sum * room;
      this.word(shape, part, word, x, y + at * h, w, s * h);
      at += s + gap;
    });
  },
  step(step) {
    const { H, W, list } = this;
    const aim = clamp(scrollY / H, 0, this.long);
    // The wheel of a mouse jumps, the scenes glide after it
    const away = Math.abs(aim - this.at);
    this.at = away > 4 || away < 0.0004 ? aim : this.at + Math.sign(aim - this.at) * Math.min(away * (1 - Math.exp(-step * 11)), Math.max(4.5, away * 3) * step);
    const at = this.at;
    let n = list.length - 1;
    while (n && at < list[n].from) n--;
    const part = list[n];
    const next = list[n + 1];
    const way = next ? clamp((at - part.from - part.rest) / part.way) : 0;
    if (!this.clear) { pen.clearRect(0, 0, W, H); this.clear = true; }
    page.angle = desk.angle + desk.rolled;
    page.spot = 0;
    desk.rolled = (at - this.part.desk.from) * 3;
    let now = this.play(part, page.shapes[0], clamp((at - part.from) / part.rest), 1 - way / 0.22, step, way, false);
    let morph = 0;
    if (way > 0) {
      const other = this.play(next, page.shapes[1], 0, (way - 0.78) / 0.22, step, 1 - way, true);
      morph = ease(0.04, 0.96, way);
      page.swell = SWELL[part.name] ?? 35;
      now = between(now, other, morph);
    }
    list.forEach((one, k) => {
      const active = k === n || (k === n + 1 && way > 0);
      if (one.active !== active) { one.active = active; seen(one.box, active ? 1 : 0); }
      const near = k === (way > 0.5 ? n + 1 : n);
      if (one.near !== near) { one.near = near; one.box.classList.toggle('near', near); }
    });
    // Without the light the next scene comes up over the last one
    if (way > 0) seen(next.box, page.gl ? 1 : smooth(0.15, 0.85, way));
    // The middle of the record goes with its shape
    if (part.name === 'desk' || (way > 0 && next.name === 'desk')) {
      const [a, b] = page.shapes;
      const middle = (i) => { const from = a.area[i] + a.area[i + 2] / 2; return morph ? mix(from, b.area[i] + b.area[i + 2] / 2, morph) : from; };
      page.hub = [middle(0), middle(1), this.part.desk.round.w / 2];
    }
    this.morph = morph;
    return now;
  },
  // `name` is how far the name and the controls are there, `type` how far the drawn letters are.
  // Letters are black on black: they take over from the shape when both are the same.
  play(part, shape, q, name, step, left, enters) {
    name = clamp(name);
    if (part.say) seen(part.say, name);
    const now = this[part.name](q, shape, part, name, clamp(1 - left / 0.08), step, left, enters);
    // Finer waves on small screens
    if (now.rings && !now.cut) { now.wave *= this.fine; now.fall *= this.fine; }
    return now;
  },

  // The loud row takes all the room
  hero(q, shape, part, name, type) {
    const loud = ease(0.3, 1, q);
    const count = part.shown.length;
    const calm = 1 - ease(0, 0.3, q);
    this.rows(shape, part, part.shown.map((_, n) => {
      const wave = 1 + 0.4 * calm * Math.sin((clock - 7) * 0.8 - n * 6.28 / count);
      return n === count - 1 ? mix(wave, 1, loud) : wave * (1 - loud);
    }), 0.03 * (1 - loud));
    part.shown.forEach((word) => seen(word, type));
    const foot = part.foot ??= all('.foot', part.box)[0];
    const v = 1 - ease(0.1, 0.35, q);
    seen(foot, v);
    style(foot, 'pointerEvents', v > 0.3 ? '' : 'none');
    return LOOKS.flow;
  },
  // From one record back to all of them
  screens(q, shape, part) {
    const { W, H, tall } = this;
    const small = tall ? W / 3.4 : Math.min(W / 7.5, H / 4.2);
    const cell = Math.exp(mix(Math.log(Math.min(W, H) * 1.15), Math.log(small), ease(0, 0.72, q)));
    shape.begin(2, 0, 0, W, H, 0.3);
    shape.more.set([W / 2, part.floor * 0.51, cell, 0.34]);
    const reach = cell * 0.46 * 0.68;
    return look(1, { rings: 0.98, base: 0.2, wave: reach * 0.8, fall: reach * 2.4, cut: 1 / reach, foot: 0.17 });
  },
  // The lines fill while the page is scrolled
  lyrics(q, shape, part, name, type) {
    const { side } = this;
    const { lines, spans, inks, high } = part;
    const count = spans.flat().length;
    const sung = clamp((q - 0.04) / 0.88) * count;
    let where = lines.length - 1;
    for (let n = 0, before = 0; n < lines.length; before += spans[n++].length) {
      if (sung < before + spans[n].length) { where = Math.min(where, n + smooth(0.55, 1, (sung - before) / spans[n].length)); break; }
    }
    const top = part.floor * 0.52 - (where * 0.55 + 1.3) * high;
    shape.begin(0, side, top, this.W - 2 * side, high * 4);
    let first = 0;
    lines.forEach((p, n) => {
      const close = clamp(1.1 - Math.abs(n - where) * 0.42, 0.16);
      shape.word(inks[n], side, top + n * high, inks[n].wide, inks[n].high, close);
      move(p, side, top + n * high);
      seen(p, type * mix(0.45, 1, close));
      spans[n].forEach((word, k) => {
        const f = clamp(sung - first - k).toFixed(3);
        if (word.f !== f) { word.f = f; word.style.setProperty('--f', f); }
      });
      first += spans[n].length;
    });
    return look(1, { lift: 0.95, rings: 0.5, wave: 150, fall: 80, foot: 0.13 });
  },
  // One long line that passes by
  see(q, shape, part, name, type) {
    const { W, side } = this;
    const { y, w, h } = part.room;
    shape.begin(0, 0, y, W, h);
    this.word(shape, part, part.shown[0], mix(side, W - side - w, ease(0.05, 0.95, q)), y, w, h);
    seen(part.shown[0], type);
    return see.now();
  },
  desk(q, shape, part, name) {
    const { round } = part;
    const r = round.w / 2;
    const hole = r * 0.32;
    shape.begin(1, round.x + r - hole, round.y + r - hole, hole * 2, hole * 2);
    shape.add(round.x + r - hole, round.y + r - hole, hole * 2, hole * 2, hole);
    desk.seen = name > 0;
    part.board ??= all('.board', part.box)[0];
    seen(part.board, name);
    seen($('beat'), name);
    return look(1, { rings: 1.12, base: 0.36, wave: r * 0.4, fall: r * 2.6, cut: 1 / (r * 0.68), turn: 1 });
  },
  // The phone comes out of the record, and the screen out of the phone
  remote(q, shape, part, name) {
    const { W, side, tall } = this;
    const floor = part.floor - 34;
    const high = floor - 104;
    const out = ease(0, 0.45, q);
    const wide = W - 2 * side - 24;
    const sw = tall ? Math.min(wide, high * 0.36 * 1.6) : Math.min(wide * 0.62, high * 0.92 * 1.6);
    const sh = sw / 1.6;
    const ph = tall ? Math.min(high * 0.46, wide * 1.2) : Math.min(high * 0.86, W * 0.36);
    const pw = ph * 0.48;
    const gap = (wide - sw - pw) * 0.5;
    const middle = 104 + (high - ph) / 2;
    const px = mix(W / 2 - pw / 2, tall ? W / 2 - pw / 2 : W / 2 - (pw + gap + sw) / 2, out);
    const py = mix(middle, tall ? floor - ph : middle, out);
    const b = [
      mix(px + pw * 0.1, tall ? W / 2 - sw / 2 : W / 2 + (pw + gap - sw) / 2, out),
      mix(py + ph * 0.1, tall ? 104 : 104 + (high - sh) / 2, out),
      mix(pw * 0.8, sw, out), mix(ph * 0.8, sh, out),
    ];
    const x = Math.min(px, b[0]);
    const y = Math.min(py, b[1]);
    shape.begin(1, x, y, Math.max(px + pw, b[0] + b[2]) - x, Math.max(py + ph, b[1] + b[3]) - y, 60 * this.fine);
    shape.add(px, py, pw, ph, pw * 0.17);
    shape.add(...b, Math.min(b[2], b[3]) * 0.07 + 6);
    // One touch, and both follow
    const u = 0.5 + 0.24 * Math.cos(q * 5 + 2.4);
    const v = 0.5 + 0.24 * Math.sin(q * 5 + 2.4);
    page.spots.set([px + pw * u, py + ph * v, pw * 0.62, 1, b[0] + b[2] * u, b[1] + b[3] * v, Math.min(b[2], b[3]) * 0.62, out]);
    page.spot = name;
    return look(1, { rings: 1, wave: 170, fall: 120, foot: 0.1 });
  },
  // One word gives its room to the other
  slow(q, shape, part, name, type) {
    const fast = ease(0.15, 0.85, q);
    this.rows(shape, part, [mix(1, 0.07, fast), mix(0.07, 1, fast)], 0.03);
    part.shown.forEach((word) => seen(word, type));
    return LOOKS.flow2;
  },
  // The second song takes the tempo of the first
  mix(q, shape, part) {
    const { W, tall } = this;
    const room = part.floor - 30 - 92;
    const pitch = tall ? W / 3.6 : W / 7;
    const tempo = ease(0.08, 0.55, q);
    const over = ease(0.55, 0.95, q);
    const x = -(this.at - part.from) * W * 0.35;
    const high = room * 0.2;
    shape.begin(3, 0, 92, W, room);
    // The song that ends gets flat, and the other one takes the room
    shape.add(0, 92 + room * mix(0.27, 0.12, over), W, high * mix(1, 0.12, over), x, pitch, 0, mix(1, 0.55, over));
    shape.add(0, 92 + room * mix(0.75, 0.56, over), W, high * mix(0.8, 1.55, over), x + pitch * (4 + 0.45 * (1 - tempo)), pitch * mix(1.36, 1, tempo), 0, mix(0.6, 1, tempo));
    return look(1, { rings: 0.95, wave: 130, fall: 95, lift: 0.75, foot: 0.13 });
  },
  // The code falls apart into votes
  vote(q, shape, part, name, type, step, left, enters) {
    const { W, tall } = this;
    const across = tall ? 5 : 7;
    const down = tall ? 4 : 3;
    const each = across * down;
    const dots = (this.codes ??= {})[each] ??= code(15 * each);
    const floor = part.floor - 40;
    const cell = Math.min(W * 0.17 / across, (floor - 84 - 56) / (8.2 * down));
    const wide = cell * across;
    const step4 = Math.min(W * 0.225, Math.max(76, wide * 1.45));
    const columnAt = (n) => W / 2 + (n - 1.5) * step4 - wide / 2;
    const big = Math.min(W * 0.62, floor - 140) / SIDE;
    const fall = ease(0.2, 0.48, q);
    const swap = ease(0.58, 0.84, q);
    const middle = 92 + (floor - 92) / 2;
    // The dark behind the code parts into four
    const pad = mix(big * 1.6, 12, fall);
    const plate = big * SIDE + pad * 2;
    let top = floor;
    shape.begin(1, 0, 0, 1, 1);
    for (let n = 0; n < 4; n++) {
      mineNow[n] = mix(mineNow[n], mine[n], 1 - Math.exp(-step * 9));
      const high = (mix(BEFORE[n], AFTER[n], swap) + mineNow[n]) * down * cell + pad * 2;
      const y = mix(middle - plate / 2, floor - high + pad, fall);
      top = Math.min(top, y);
      shape.add(mix(W / 2 - plate / 2 + n * plate / 4 - (n ? 16 : 0), columnAt(n) - pad, fall), y, mix(plate / 4 + (n % 3 ? 32 : 16), wide + pad * 2, fall), mix(plate, high, fall), 14);
    }
    const x0 = mix(W / 2 - plate / 2, columnAt(0) - pad, fall);
    shape.area.set([x0, top, W - 2 * x0, mix(middle + plate / 2, floor + pad, fall) - top]);
    // Where a square is when the votes are like this
    const place = (votes, index) => {
      let n = 0;
      let i = index;
      while (i >= votes[n] * each) { i -= votes[n] * each; n++; }
      return [columnAt(n) + (i % across) * cell, floor - (Math.floor(i / across) + 1) * cell];
    };
    // Squares grow out of the dark and go back into it
    const grown = clamp(1 - left / 0.5);
    this.clear = false;
    pen.fillStyle = '#a79df5';
    if (grown > 0) dots.forEach(([cx, cy, own], order) => {
      const [ax, ay] = place(BEFORE, order);
      const [bx, by] = place(AFTER, order);
      const f = smooth(own * 0.45, own * 0.45 + 0.55, fall);
      const s = smooth(own * 0.4, own * 0.4 + 0.6, swap);
      const x = mix(mix(W / 2 + (cx - SIDE / 2) * big, ax, f), bx, s);
      const y = mix(mix(middle + (cy - SIDE / 2) * big, ay, f), by, s) - Math.sin(s * 3.14) * 40 * own;
      const far = enters ? Math.hypot(cx - SIDE / 2, cy - SIDE / 2) / (SIDE * 0.71) : own;
      const side = mix(big, cell, f) * 0.9;
      const g = smooth(far * 0.6, far * 0.6 + 0.4, grown);
      pen.fillRect(x + side * (1 - g) / 2, y + side * (1 - g) / 2, side * g, side * g);
    });
    const chips = smooth(0.46, 0.52, q) * name;
    pen.fillStyle = '#1ed760';
    cols.forEach((one, n) => {
      const votes = mix(BEFORE[n], AFTER[n], swap);
      const edge = floor - Math.ceil(votes * down) * cell;
      const g = mineNow[n] * grown;
      if (g > 0.01) for (let i = 0; i < each; i++) pen.fillRect(columnAt(n) + (i % across) * cell, edge - (Math.floor(i / across) + 1) * cell - (1 - mineNow[n]) * 60, cell * 0.9, cell * 0.9 * g);
      move(one, columnAt(n) + wide / 2 - W * 0.085, edge - mineNow[n] * down * cell - 66);
      if (swap === 0 || swap === 1) style(one, 'height', `${Math.round(floor - edge + mine[n] * down * cell + 66)}px`);
      const text = Math.round(votes) + mine[n];
      if (one.firstChild.textContent !== String(text)) { one.firstChild.textContent = text; one.setAttribute('aria-label', `Vote, ${text} so far`); }
      const first = swap > 0.9 && AFTER[n] + mine[n] === Math.max(...AFTER.map((v, i) => v + mine[i]));
      if (one.first !== first) { one.first = first; one.classList.toggle('next', first); }
      seen(one, chips);
    });
    return look(1, { rings: 0.95, wave: 150, fall: 95, foot: 0.13 });
  },
  // Four devices fall into time
  time(q, shape, part, name, type) {
    const { W } = this;
    const { x, y, w, h } = part.room;
    const late = 1 - ease(0.05, 0.62, q);
    shape.begin(0, 0, y, W, h);
    part.shown.forEach((word, n) => {
      const off = [0.3, -0.36, 0.42, -0.26][n] * W * late + Math.sin(clock * 1.7 + n * 1.9 * late) * W * 0.01;
      this.word(shape, part, word, x + off, y + h * n * 0.256, w, h * 0.232);
      seen(word, type);
    });
    return LOOKS.flow2;
  },
  // A year, and its months grow
  stats(q, shape, part, name) {
    const { W, side } = this;
    const days = Math.round(365 * ease(0, 0.8, q));
    if (part.days !== days) $('day').textContent = part.days = days;
    seen(this.count, name);
    const floor = part.floor - 26;
    const room = floor - this.countAt - this.countHigh - 70;
    const each = (W - 2 * side) / 12;
    const wide = each * 0.62;
    shape.begin(1, side, floor - room, W - 2 * side, room);
    MONTHS.forEach((v, n) => {
      const born = smooth(n / 12 * 0.6, n / 12 * 0.6 + 0.4, clamp(q / 0.8));
      const high = Math.max(wide, room * mix(0.12, v, born));
      shape.add(side + n * each + (each - wide) / 2, floor - high, wide, high, wide / 2);
    });
    return look(1, { rings: 1, wave: each * 1.1 + 40, fall: each * 0.35 + 36, foot: 0.13 });
  },
  // Lines that pass each other, on a dark band to be easy to read
  all(q, shape, part, name) {
    const { W } = this;
    const { rows, places, inks } = part;
    const last = places.at(-1);
    const [top, high] = [places[0].y - 14, last.y + last.h - places[0].y + 28];
    shape.begin(1, 0, top, W, high);
    rows.forEach((ul, n) => {
      const over = Math.max(0, inks[n].wide - W);
      const x = -over * (n % 2 ? 1 - q : q);
      shape.add(-80, top + high * n / rows.length, W + 160, high / rows.length + 1, 0);
      move(ul, x, 0);
      seen(ul, name);
    });
    return look(1, { rings: 1, wave: 190, fall: 100 });
  },
  get(q, shape, part, name, type) {
    this.rows(shape, part, part.shown.map(() => 1), 0.03);
    part.shown.forEach((word) => seen(word, type));
    part.more ??= all('.files, .get > p', part.box);
    part.more.forEach((one) => seen(one, name));
    return LOOKS.flow3;
  },
};

// The songs of the mix, for pages that stand still.
all('.lanes div').forEach((lane) => {
  const high = (x) => 48 * (0.1 + 0.9 * (0.5 + 0.5 * Math.cos(x * 6.2832)) ** 2 * (0.42 + 0.58 * (0.5 + 0.5 * Math.cos(x * 1.5708)) ** 2));
  let over = 'M0 50';
  let under = '';
  for (let x = 0; x <= 1600; x += 5) {
    over += `L${x} ${(50 - high(x / 130)).toFixed(1)}`;
    under = `L${x} ${(50 + high(x / 130)).toFixed(1)}${under}`;
  }
  lane.innerHTML = `<svg viewBox="0 0 1600 100" preserveAspectRatio="none"><path d="${over}${under}z"/></svg>`;
});

// Who moves with the keyboard gets to the scene of what has the focus.
const goTo = (part, q = 0.9) => scrollTo(0, (part.from + part.rest * q) * show.H);
$('stage').addEventListener('focusin', (e) => {
  const part = show.list.find((one) => one.box.contains(e.target));
  if (show.on && part && !part.near) goTo(part, part.name === 'hero' ? 0 : 0.9);
});
all('a[href="#get"]').forEach((a) => a.addEventListener('click', (e) => { if (show.on) { e.preventDefault(); goTo(show.part.get, 1); } }));

// Scenes one below the other: the light changes where they meet, and flows around the letters.
function pageLook(high) {
  const lookOf = (scene) => (scene.classList.contains('see') ? see.now() : LOOKS[scene.dataset.field]);
  let now = lookOf(scenes[0]);
  for (const scene of scenes.slice(1)) {
    const box = scene.getBoundingClientRect();
    if (box.top >= high - 2) break;
    now = between(now, lookOf(scene), smooth(high * 0.95, high * 0.3, box.top));
  }
  const shape = page.shapes[0].begin(0, 0, 0, page.wide, page.high);
  for (const part of show.list) for (const word of part.words) {
    const b = word.getBoundingClientRect();
    if (word.ink && b.width && b.bottom > -80 && b.top < high + 80 && shape.count < MOST) shape.word(word.ink, b.left, b.top, b.width, b.height);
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
    const aim = show.step(step);
    // The letters that are needed come first, and later one more in every picture
    let ink = page.needed();
    if (ink) while (ink && page.prepare(ink)) ink = page.needed();
    else page.prepare();
    // However fast somebody scrolls, the light only changes softly
    light = light ? between(light, aim, 1 - Math.exp(-step * 6)) : aim;
    page.phase += step * 1.3;
    page.draw(light, clock, show.morph, Math.min(0, show.long * show.H - scrollY));
  } else if (dirty || desk.busy) {
    const now = pageLook(high);
    for (let ink; (ink = page.needed()) && page.prepare(ink););
    page.draw(now, clock);
  }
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
    const box = show.on ? null : record.getBoundingClientRect();
    const seen = show.on ? this.seen : box.top < high && box.bottom > 0;
    this.seen = false;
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
    if (!show.on || !page.gl) $('disc').style.transform = `rotate(${this.angle + this.rolled}rad)`;
    if (seen && !still.matches) page.phase += this.rate * step * 2.2;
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

show.set();
// Text is measured again with its own font
if (document.fonts) Promise.all([document.fonts.load('900 40px Broad'), document.fonts.ready]).then(() => {
  page.inks.forEach((ink) => { if (/^(sung|all)\d/.test(ink.key)) ink.wide = 0; });
  show.size();
}).catch(() => {});
requestAnimationFrame(frame);
