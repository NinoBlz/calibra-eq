// Pure helpers for the charts.
export const logX = (lo, hi, left, right) => (f) =>
  left + ((right - left) * Math.log(f / lo)) / Math.log(hi / lo);

export const linearX = (lo, hi, left, right) => (v) =>
  left + ((right - left) * (v - lo)) / (hi - lo);

export const linearY = (lo, hi, top, bottom) => (v) =>
  bottom - ((bottom - top) * (Math.min(hi, Math.max(lo, v)) - lo)) / (hi - lo);

export const path = (xs, ys, breaksBefore = () => false) =>
  xs.map((x, i) => `${i === 0 || breaksBefore(i) ? "M" : "L"}${x.toFixed(1)} ${ys[i].toFixed(1)}`).join("");

export const formatHz = (f) =>
  f < 1000 ? `${Math.round(f)} Hz` : `${(f / 1000).toLocaleString("fr-FR", { maximumFractionDigits: 2 })} kHz`;

export const nearestIndex = (sorted, value) => {
  let best = 0;
  sorted.forEach((v, i) => {
    if (Math.abs(Math.log(v / value)) < Math.abs(Math.log(sorted[best] / value))) best = i;
  });
  return best;
};

// An 80 dB window in steps of 20 whose top clears the loudest band.
export const rtaRange = (levels) => {
  const max = levels.length ? Math.ceil((Math.max(...levels) + 3) / 20) * 20 : 0;
  return { min: max - 80, max };
};
