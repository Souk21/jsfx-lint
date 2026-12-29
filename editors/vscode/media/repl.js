const DELAY = 1000;
const MAX_HISTORY = 100;
const MAX_ENTRIES = 200;

/**
 * `entries` are what is in the log: `{ code, label, output, kind }`, where `kind` is `"result"`, `"error"` or `"pending"`.
 * `history` is the code that was run, oldest first.
 */
const state = { entries: [], history: [], draft: "", ...vscode.getState() };
/** The response was lost with the previous page */
for (const entry of state.entries) {
  if (entry.kind === "pending") {
    setResult(entry, "error", "Result lost: the view was closed");
  }
}
/** Position in the history. It's the length of the history while the user is typing something new. */
let position = state.history.length;
/** What was typed before browsing the history */
let typed = "";
/** ID and label of the instance that runs the code */
let target;
/** Why there is no target */
let reason;
/** Entry whose result is not known yet */
let pending;

const message = create("div", "message", { role: "status", hidden: true });
const log = create("div", "log", { tabIndex: 0, role: "log", ariaLabel: "Results" });
const input = create("textarea", "", {
  rows: 1,
  placeholder: "Run code in the effect",
  title: "Shift+Enter for a new line, Up and Down for the history",
  ariaLabel: "Code",
  value: state.draft,
  spellcheck: false,
});
document.body.append(message, log, create("div", "prompt", {}, createIcon("chevron-right"), input));

const poller = new Poller({
  getQuery: () => ({ isBackground: true }),
  getDelay: () => DELAY,
  onResponse({ source, label, reason: newReason }) {
    target = source && { instance: JSON.parse(source), label };
    if (newReason !== reason) {
      message.hidden = true;
    }
    reason = newReason;
  },
  onMessage(data) {
    if (data.type === "evaluated" && pending) {
      setResult(pending, data.isOk ? "result" : "error", data.output);
      pending = undefined;
      show();
    } else if (data.type === "clear") {
      // The history is kept, and so is the code that is still running, to show its result
      state.entries = pending ? [pending] : [];
      message.hidden = true;
      show();
      input.focus();
    }
  },
});
poller.send();
resize();
show();

function setResult(entry, kind, output) {
  Object.assign(entry, { kind, output });
}

function run() {
  const code = input.value.trim();
  if (!code || pending) {
    return;
  }
  if (!target) {
    // The reason is unknown for a moment
    setText(message, reason ?? "");
    message.hidden = !reason;
    return;
  }
  pending = { code, label: target.label, output: "", kind: "pending" };
  state.entries = [...state.entries, pending].slice(-MAX_ENTRIES);
  if (state.history.at(-1) !== code) {
    state.history = [...state.history, code].slice(-MAX_HISTORY);
  }
  position = state.history.length;
  setInput("");
  show();
  vscode.postMessage({ type: "evaluate", params: { code, instance: target.instance } });
}

function setInput(text) {
  input.value = text;
  input.setSelectionRange(text.length, text.length);
  onInput();
}

function onInput() {
  state.draft = input.value;
  vscode.setState(state);
  resize();
}

/** As high as its text, up to the maximum of the style sheet */
function resize() {
  input.style.height = "auto";
  // The height includes the borders
  input.style.height = `${input.scrollHeight + input.offsetHeight - input.clientHeight}px`;
}

function show() {
  vscode.setState(state);
  let previous;
  log.replaceChildren(
    ...state.entries.flatMap(({ code, label, output, kind }) => {
      const elements = [create("div", "code", {}, code)];
      if (label !== previous) {
        elements.unshift(create("div", "target", {}, label));
        previous = label;
      }
      if (output || kind === "pending") {
        elements.push(create("div", kind, {}, output || "…"));
      }
      return elements;
    }),
  );
  log.scrollTop = log.scrollHeight;
}

input.addEventListener("input", () => {
  position = state.history.length;
  onInput();
});
input.addEventListener("keydown", (event) => {
  // Enter and the arrows are also used to choose a character in some languages
  if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) {
    return;
  }
  if (event.key === "Enter") {
    event.preventDefault();
    run();
    return;
  }
  const { value, selectionStart, selectionEnd } = input;
  // The arrows still move between the lines of the code
  const isUp = event.key === "ArrowUp" && !value.slice(0, selectionStart).includes("\n");
  const isDown = event.key === "ArrowDown" && !value.slice(selectionEnd).includes("\n");
  const next = position + (isUp ? -1 : 1);
  if ((!isUp && !isDown) || next < 0 || next > state.history.length) {
    return;
  }
  event.preventDefault();
  if (position === state.history.length) {
    typed = value;
  }
  position = next;
  setInput(state.history[position] ?? typed);
});
