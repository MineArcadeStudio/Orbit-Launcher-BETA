// Pixel-art landscapes for instance tiles: each instance gets its own little world, drawn once from its id.
const rng = (seed) => () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const hash = (text) => [...String(text)].reduce((h, c) => (Math.imul(h, 31) + c.charCodeAt(0)) | 0, 7);
const shade = (hex, f) => {
  const n = parseInt(hex.slice(1), 16);
  return `rgb(${[n >> 16, (n >> 8) & 255, n & 255].map((v) => Math.max(0, Math.min(255, Math.round(v * f))))})`;
};

const THEMES = {
  meadow: { sky: ['#6fb6ff', '#bfe3ff'], sun: '#fff3b0', top: '#5fae3a', dirt: '#866043', stone: '#7d7d7d', trees: 'oak', water: '#3f76e4', h: .55 },
  snow: { sky: ['#9fb8d6', '#e3edf7'], top: '#f4f8fb', dirt: '#866043', stone: '#7d7d7d', trees: 'pine', snow: true, h: .5 },
  night: { sky: ['#160f2e', '#3b2a6b'], stars: true, moon: true, top: '#3d6b4a', dirt: '#4a3a2e', stone: '#4a4a55', trees: 'none', h: .62 },
  sky: { sky: ['#79c0ff', '#dff1ff'], sun: '#fff6c4', island: true, top: '#5fae3a', dirt: '#866043', stone: '#7d7d7d', trees: 'oak', h: .5 },
  desert: { sky: ['#f2b36b', '#fde2b0'], sun: '#fff1c9', top: '#e3cf8f', dirt: '#d5bd7a', stone: '#b59a5d', trees: 'none', h: .6 },
  nether: { sky: ['#2a0b0b', '#5c1a12'], top: '#7a2a24', dirt: '#5e1f1b', stone: '#3b1412', trees: 'none', lava: true, h: .58 },
};

/** Which world an instance gets: from its name where it hints one, otherwise steady per id. */
export function themeFor(item) {
  const name = `${item.name ?? ''}`.toLowerCase();
  if (item.tags?.includes('orbit-client')) return 'night';
  if (/christmas|xmas|snow|winter|frost|ice/.test(name)) return 'snow';
  if (/sky ?block|sky|island|void/.test(name)) return 'sky';
  if (/nether|hell|fire/.test(name)) return 'nether';
  if (/desert|sand|dune/.test(name)) return 'desert';
  const pick = ['meadow', 'meadow', 'snow', 'desert', 'sky'];
  return pick[Math.abs(hash(item.id ?? name)) % pick.length];
}

export function drawScene(canvas, item) {
  const s = THEMES[themeFor(item)];
  const W = canvas.width, H = canvas.height, b = Math.max(4, Math.round(W / 40));
  const x = canvas.getContext('2d'), r = rng(hash(item.id ?? item.name));
  const g = x.createLinearGradient(0, 0, 0, H);
  g.addColorStop(0, s.sky[0]); g.addColorStop(1, s.sky[1]);
  x.fillStyle = g; x.fillRect(0, 0, W, H);
  if (s.stars) for (let i = 0; i < W / 6; i++) { x.fillStyle = `rgba(255,255,255,${.3 + r() * .7})`; x.fillRect(Math.floor(r() * W / 2) * 2, Math.floor(r() * H * .3) * 2, 2, 2); }
  if (s.sun) { x.fillStyle = s.sun; x.fillRect(W * (.6 + r() * .25), H * .12, b * 2.5, b * 2.5); }
  if (s.moon) { x.fillStyle = '#e9e6ff'; x.fillRect(W * .7, H * .1, b * 2, b * 2); x.fillStyle = '#c9c4ee'; x.fillRect(W * .7 + b, H * .1 + b * .5, b * .5, b * .5); }
  if (!s.stars && !s.lava) for (let c = 0; c < 3; c++) {
    x.fillStyle = 'rgba(255,255,255,.85)';
    const cx = r() * W, cy = H * (.08 + r() * .18);
    for (let k = 0; k < 4; k++) x.fillRect(Math.floor((cx + k * b * 1.2) / b) * b, Math.floor((cy + (k % 2) * b * .5) / b) * b, b * 2, b);
  }
  const cols = Math.ceil(W / b), rows = Math.ceil(H / b), a = r() * 6, a2 = r() * 6;
  const hgt = (i) => Math.floor(rows * s.h + Math.sin(i * .18 + a) * rows * .09 + Math.sin(i * .05 + a2) * rows * .12);
  const block = (i, j, c) => { x.fillStyle = shade(c, .88 + r() * .22); x.fillRect(i * b, j * b, b, b); };
  const islandTop = (i) => Math.floor(rows * .48 + ((Math.abs(i - cols * .45) / (cols * .3)) ** 2) * 3);
  if (s.island) {
    for (let i = 0; i < cols; i++) {
      const d = Math.abs(i - cols * .45);
      if (d > cols * .3) continue;
      const top = islandTop(i), depth = Math.floor((1 - (d / (cols * .3)) ** 1.5) * rows * .32);
      for (let j = top; j < top + depth; j++) block(i, j, j === top ? s.top : j < top + 3 ? s.dirt : s.stone);
    }
  } else {
    for (let i = 0; i < cols; i++) {
      const t = hgt(i);
      for (let j = t; j < rows; j++) block(i, j, j === t ? s.top : j < t + 3 ? s.dirt : s.stone);
      if (s.snow) { x.fillStyle = '#fff'; x.fillRect(i * b, t * b, b, b * .4); }
    }
    const fluid = s.water ?? (s.lava ? '#f07a1c' : null);
    if (fluid) for (let i = 0; i < cols; i++) {
      const t = hgt(i), lvl = Math.floor(rows * .68);
      for (let j = lvl; j < t; j++) { x.fillStyle = shade(fluid, .9 + r() * .15); x.fillRect(i * b, j * b, b, b); }
    }
  }
  const trees = s.island ? [Math.floor(cols * .33), Math.floor(cols * .55)] : [...Array(Math.floor(cols / 9))].map(() => Math.floor(r() * cols));
  for (const i of trees) {
    const t = s.island ? islandTop(i) : hgt(i);
    if (!s.island && s.water && t > rows * .68) continue;
    if (s.trees === 'oak') { for (let k = 1; k <= 4; k++) block(i, t - k, '#6b4f2a'); for (let dx = -2; dx <= 2; dx++) for (let dy = 5; dy <= 7; dy++) if (!(Math.abs(dx) === 2 && dy === 7)) block(i + dx, t - dy, '#3f8a2c'); }
    if (s.trees === 'pine') {
      for (let k = 1; k <= 3; k++) block(i, t - k, '#5a3e22');
      for (let L = 0; L < 4; L++) {
        const w = 3 - Math.floor(L * .8), y = (t - 4 - L * 1.5) | 0;
        for (let dx = -w; dx <= w; dx++) { block(i + dx, y, '#2f5d3a'); x.fillStyle = '#fff'; x.fillRect((i + dx) * b, y * b, b, b * .35); }
      }
    }
  }
  if (s.snow) { x.fillStyle = 'rgba(255,255,255,.9)'; for (let i = 0; i < W / 5; i++) x.fillRect(r() * W, r() * H * .7, 2, 2); }
}

/** Draw every `canvas[data-scene]` inside root, using the item each one names. */
export function paintScenes(root, lookup) {
  for (const canvas of root.querySelectorAll('canvas[data-scene]')) {
    const item = lookup(canvas.dataset.scene);
    if (item) drawScene(canvas, item);
  }
}
