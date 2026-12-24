// The sound card choices, kept from one launch to the next. The noise level is
// left out on purpose: the application always starts quiet.
const KEY = "calibra-carte";

export function loadChoices(store) {
  try {
    return JSON.parse(store.getItem(KEY)) ?? {};
  } catch {
    return {};
  }
}

export function saveChoice(store, id, value) {
  store.setItem(KEY, JSON.stringify({ ...loadChoices(store), [id]: value }));
}

/** The remembered entry of a list if it is there, otherwise the current one. */
export const wanted = (names, remembered, current) => (names.includes(remembered) ? remembered : current);
