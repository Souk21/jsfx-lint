const DELAY = 100;
/** In the order of the list */
const KINDS = [
  ["variable", "Variables"],
  ["string", "Named strings"],
  ["numbered", "Strings 0-63"],
  ["system", "System variables"],
  ["global", "Globals"],
];
const collator = new Intl.Collator("en", { numeric: true, sensitivity: "base" });

/** `pins` are the names of the variables to show first, by key. `expressions` are in the order in which they were added. */
const state = { filter: "", pins: {}, expressions: [], ...vscode.getState() };
/** Sorted */
let variables = [];
/** `{ value, error, isChanged }` of each expression, by text. There is nothing until it's evaluated. */
let evaluated = new Map();
/** Values that were shown before, by key, to find the ones that change */
let previous = new Map();
let source;
let hasValues = false;
/**
 * `{ header }`, or `{ key, name, kind, value, error, isChanged }`. There is no `value` if a pinned variable doesn't exist, or if
 * an expression has an `error`.
 */
let rows = [];

const filter = create("input", "", {
  type: "text",
  placeholder: "Filter",
  title: "Name, or text of a string",
  ariaLabel: "Filter",
  value: state.filter,
  spellcheck: false,
});
const expression = create("input", "", {
  type: "text",
  placeholder: "Add expression",
  title: "e.g. buf[i] + 1",
  ariaLabel: "Add an expression",
  spellcheck: false,
});
const message = create("div", "message", { role: "status", hidden: true });
const list = new VirtualList({ label: "Variables", createRow, updateRow });
const content = create("div", "content", {}, list.element);
document.body.append(create("div", "toolbar", {}, filter, expression), message, content);

filter.addEventListener("input", () => {
  state.filter = filter.value;
  vscode.setState(state);
  list.element.scrollTop = 0;
  show();
});

expression.addEventListener("keydown", (event) => {
  const text = expression.value.trim();
  if (event.key !== "Enter" || event.isComposing || !text) {
    return;
  }
  if (!state.expressions.includes(text)) {
    state.expressions.push(text);
  }
  vscode.setState(state);
  expression.value = "";
  list.element.scrollTop = 0;
  show();
  poller.refresh();
});

const poller = new Poller({
  getQuery: () => ({ expressions: [...state.expressions] }),
  getDelay: () => DELAY,
  onResponse,
});
poller.send();

function onResponse({ result, message: text, isTemporary, source: newSource }, { expressions }) {
  if (result) {
    const values = new Map();
    const isComparable = source === newSource;
    source = newSource;
    const isChanged = (key, value) => {
      values.set(key, value);
      return isComparable && previous.has(key) && previous.get(key) !== value;
    };
    variables = result.variables
      .map((variable) => {
        const key = keyOf(variable);
        return { ...variable, key, isChanged: isChanged(key, variable.value) };
      })
      .sort((a, b) => collator.compare(a.name, b.name));
    evaluated = new Map(
      expressions.map((text, index) => {
        const item = result.expressions[index];
        return [text, { ...item, isChanged: isChanged(expressionKey(text), item.value) }];
      }),
    );
    previous = values;
    hasValues = true;
  } else if (!isTemporary) {
    hasValues = false;
  }
  content.classList.toggle("is-old", !result);
  content.hidden = !hasValues;
  show(text ?? (result?.isInitPending ? "@init has not run yet" : ""));
}

/** `text` is the message, which stays the same by default */
function show(text = message.dataset.text ?? "") {
  message.dataset.text = text;
  const words = state.filter.toLowerCase().split(/\s+/).filter(Boolean);
  const isShown = ({ name, value, kind }) => {
    const isText = kind === "string" || kind === "numbered";
    const searched = `${name}\n${isText ? value : ""}`.toLowerCase();
    return words.every((word) => searched.includes(word));
  };
  const byKey = new Map(variables.map((variable) => [variable.key, variable]));
  rows = [];
  const add = (header, items) => {
    if (items.length) {
      rows.push({ header }, ...items);
    }
  };
  const watched = state.expressions.map((text) => ({
    ...evaluated.get(text),
    key: expressionKey(text),
    name: text,
    kind: "expression",
  }));
  add("Expressions", watched.filter(isShown));
  const pinned = Object.entries(state.pins).map(
    ([key, name]) => byKey.get(key) ?? { key, name, kind: key.split(":", 1)[0] },
  );
  add("Pinned", pinned.filter(isShown).sort((a, b) => collator.compare(a.name, b.name)));
  const found = variables.filter((variable) => !(variable.key in state.pins) && isShown(variable));
  for (const [kind, header] of KINDS) {
    add(
      header,
      found.filter((variable) => variable.kind === kind),
    );
  }
  const isEmpty = hasValues && !rows.length;
  const empty = words.length ? "No results" : "No variables";
  setText(message, text || (isEmpty ? empty : ""));
  message.hidden = !message.textContent;
  list.setCount(rows.length);
}

/** Names are case-insensitive. A numbered string can't be confused with a variable. */
function keyOf({ kind, name }) {
  return `${kind}:${name.toLowerCase()}`;
}

function expressionKey(text) {
  return `expression:${text}`;
}

function createRow() {
  const pin = create("button", "pin", { type: "button" }, createIcon("pin"));
  const memory = create(
    "button",
    "memory",
    { type: "button", title: "Show in Memory", ariaLabel: "Show in Memory" },
    createIcon("memory"),
  );
  const row = create(
    "div",
    "row",
    {},
    create("span", "name"),
    create("span", "value"),
    memory,
    pin,
  );
  pin.addEventListener("click", () => {
    const { key, name, kind } = row.item;
    if (kind === "expression") {
      state.expressions = state.expressions.filter((text) => text !== name);
    } else if (key in state.pins) {
      delete state.pins[key];
    } else {
      state.pins[key] = name;
    }
    vscode.setState(state);
    show();
  });
  memory.addEventListener("click", () =>
    vscode.postMessage({ type: "showMemory", start: row.item.name }),
  );
  return row;
}

function updateRow(row, index) {
  const item = rows[index];
  const [name, value, memory, pin] = row.children;
  row.item = item;
  const isHeader = item.header !== undefined;
  row.classList.toggle("header", isHeader);
  value.hidden = pin.hidden = isHeader;
  setText(name, item.header ?? item.name);
  name.title = isHeader ? "" : item.name;
  const isText = item.kind === "string" || item.kind === "numbered";
  memory.hidden = isHeader || isText || !(item.value >= 0);
  if (isHeader) {
    return;
  }
  const isExpression = item.kind === "expression";
  const exists = item.value !== undefined;
  const missing = isExpression ? (item.error ?? "…") : "not found";
  const text = !exists ? missing : isText ? JSON.stringify(item.value) : formatValue(item.value);
  setText(value, text);
  value.title = text;
  value.classList.toggle("text", isText);
  value.classList.toggle("none", !exists);
  value.classList.toggle("is-changed", item.isChanged === true);
  if (isExpression) {
    setIcon(pin.firstChild, "close");
    pin.title = "Remove";
    pin.ariaLabel = `Remove ${item.name}`;
    pin.removeAttribute("aria-pressed");
    return;
  }
  const isPinned = item.key in state.pins;
  setIcon(pin.firstChild, isPinned ? "pinned" : "pin");
  pin.title = isPinned ? "Unpin" : "Pin";
  pin.ariaLabel = `Pin ${item.name}`;
  pin.setAttribute("aria-pressed", isPinned);
}
