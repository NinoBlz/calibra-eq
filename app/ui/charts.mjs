import { logX, linearX, linearY, path, formatHz, nearestIndex, rtaRange } from "./scale.mjs";

const TICKS = [31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
const RANGE = [20, 20000];
const MIN_COHERENCE = 0.6;

// Draws one chart. `series` is a list of {freqs, values, name, cls, wraps, fadeBy}.
export function draw(svg, { min, max, step, unit, series }) {
  const width = svg.clientWidth, height = svg.clientHeight;
  const x = logX(...RANGE, 36, width - 8);
  const y = linearY(min, max, 6, height - 18);
  let out = "";
  for (let v = min; v <= max + 1e-9; v += step) {
    out += `<line class="grid" x1="36" x2="${width - 8}" y1="${y(v)}" y2="${y(v)}"/>`;
    out += `<text x="30" y="${y(v) + 4}" text-anchor="end">${+v.toFixed(2)}</text>`;
  }
  for (const f of TICKS) {
    out += `<line class="grid" y1="6" y2="${height - 18}" x1="${x(f)}" x2="${x(f)}"/>`;
    out += `<text x="${x(f)}" y="${height - 4}" text-anchor="middle">${f < 1000 ? f : f / 1000 + "k"}</text>`;
  }
  for (const s of series) {
    const xs = s.freqs.map(x), ys = s.values.map(y);
    const jump = (i) => s.wraps && Math.abs(s.values[i] - s.values[i - 1]) > 180;
    if (s.fadeBy) {
      // the whole curve faint, the trustworthy parts solid on top
      out += `<path class="curve ${s.cls} faded" d="${path(xs, ys, jump)}"/>`;
      const weak = (i) => s.fadeBy[i] < MIN_COHERENCE;
      const solid = xs.map((_, i) => i).filter((i) => !weak(i));
      out += `<path class="curve ${s.cls}" d="${path(solid.map((i) => xs[i]), solid.map((i) => ys[i]),
        (k) => solid[k] !== solid[k - 1] + 1 || jump(solid[k]))}"/>`;
    } else {
      out += `<path class="curve ${s.cls}" d="${path(xs, ys, jump)}"/>`;
    }
  }
  out += `<line class="cursor" y1="6" y2="${height - 18}" x1="-10" x2="-10"/>`;
  svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
  svg.innerHTML = out;
  svg.chart = { x, series, unit, width };
  moveCursor(svg);
}

function moveCursor(svg) {
  const line = svg.querySelector(".cursor");
  if (line && svg.hoverX != null) {
    line.setAttribute("x1", svg.hoverX);
    line.setAttribute("x2", svg.hoverX);
  }
}

// Crosshair and tooltip with every curve's value at the pointed frequency.
export function hover(svg, tooltip) {
  svg.addEventListener("pointermove", (e) => {
    const c = svg.chart;
    if (!c || !c.series.length) return;
    const px = e.clientX - svg.getBoundingClientRect().left;
    const f = RANGE[0] * (RANGE[1] / RANGE[0]) ** ((px - 36) / (c.width - 44));
    const i = nearestIndex(c.series[0].freqs, f);
    svg.hoverX = c.x(c.series[0].freqs[i]);
    moveCursor(svg);
    // stored curves may come from another sample rate: match each by frequency
    const at = c.series[0].freqs[i];
    tooltip.textContent = [formatHz(at),
      ...c.series.map((s) => `${s.name} : ${s.values[nearestIndex(s.freqs, at)].toFixed(c.unit ? 1 : 2)}${c.unit}`)].join("\n");
    tooltip.hidden = false;
    tooltip.style.left = `${Math.min(e.clientX + 12, innerWidth - 210)}px`;
    tooltip.style.top = `${e.clientY + 12}px`;
  });
  svg.addEventListener("pointerleave", () => {
    tooltip.hidden = true;
    svg.hoverX = -10;
    moveCursor(svg);
  });
}

// Impulse response against time, with the compensated delay marked.
export function drawImpulse(svg, impulse) {
  const width = svg.clientWidth, height = svg.clientHeight;
  const y = linearY(-1, 1, 6, height - 18);
  let out = "";
  for (const v of [-1, -0.5, 0, 0.5, 1]) {
    out += `<line class="grid" x1="36" x2="${width - 8}" y1="${y(v)}" y2="${y(v)}"/>`;
    out += `<text x="30" y="${y(v) + 4}" text-anchor="end">${v}</text>`;
  }
  if (impulse) {
    const { start_ms: start, step_ms: step, values, delay_ms: delay } = impulse;
    const end = start + step * values.length;
    const x = linearX(start, end, 36, width - 8);
    for (let t = Math.ceil(start / 20) * 20; t <= end; t += 20) {
      out += `<line class="grid" y1="6" y2="${height - 18}" x1="${x(t)}" x2="${x(t)}"/>`;
      out += `<text x="${x(t)}" y="${height - 4}" text-anchor="middle">${t} ms</text>`;
    }
    out += `<line class="impulse-mark" y1="6" y2="${height - 18}" x1="${x(delay)}" x2="${x(delay)}"/>`;
    out += `<path class="curve measured" d="${path(values.map((_, i) => x(start + i * step)), values.map(y))}"/>`;
  }
  svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
  svg.innerHTML = out;
}

// Third-octave spectrum as bars. `bands` is [[center Hz, level dB]].
export function drawRta(svg, bands) {
  const width = svg.clientWidth, height = svg.clientHeight;
  const { min, max } = rtaRange(bands.map((b) => b[1]));
  const y = linearY(min, max, 6, height - 18);
  const x = logX(17.8, 22400, 36, width - 8);
  let out = "";
  for (let v = min; v <= max; v += 20) {
    out += `<line class="grid" x1="36" x2="${width - 8}" y1="${y(v)}" y2="${y(v)}"/>`;
    out += `<text x="30" y="${y(v) + 4}" text-anchor="end">${v}</text>`;
  }
  for (const f of TICKS) out += `<text x="${x(f)}" y="${height - 4}" text-anchor="middle">${f < 1000 ? f : f / 1000 + "k"}</text>`;
  const half = 10 ** 0.05;
  for (const [f, level] of bands) {
    const left = x(f / half) + 1, right = x(f * half) - 1, top = y(level), base = height - 18;
    out += `<rect class="bar" x="${left.toFixed(1)}" y="${top.toFixed(1)}" width="${Math.max(1, right - left).toFixed(1)}" height="${Math.max(0, base - top).toFixed(1)}" rx="2"><title>${formatHz(f)} : ${level.toFixed(1)} dB</title></rect>`;
  }
  svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
  svg.innerHTML = out;
}
