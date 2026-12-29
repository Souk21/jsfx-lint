/** Used by all the views */
const vscode = acquireVsCodeApi();

/** Same height as `.row` */
const ROW_HEIGHT = 22;
/** Rows that are drawn above and below the visible ones */
const ROW_MARGIN = 4;

/** Creates an element. Other `properties` than the class are set as they are. */
function create(tag, className = "", properties = {}, ...children) {
  const element = Object.assign(document.createElement(tag), { className }, properties);
  element.append(...children);
  return element;
}

/** Only changes the page if needed, so that the selection of the user is kept */
function setText(element, text) {
  if (element.textContent !== text) {
    element.textContent = text;
  }
}

/**
 * Asks for the values again and again, while waiting for each response. `getQuery` returns the parameters, or `null` if there
 * is nothing to ask yet. `getDelay` is the time until the next request, in ms.
 */
class Poller {
  timer;
  isWaiting = false;
  isOutdated = false;

  constructor({ getQuery, getDelay, onResponse, onMessage }) {
    this.getQuery = getQuery;
    this.getDelay = getDelay;
    window.addEventListener("message", ({ data }) => {
      if (data.type === "response") {
        this.isWaiting = false;
        onResponse(data, this.query);
        this.timer = setTimeout(() => this.send(), this.isOutdated ? 0 : getDelay());
      } else if (data.type === "refresh") {
        this.refresh();
      } else {
        onMessage?.(data);
      }
    });
  }

  /** Doesn't wait for the delay, e.g. because the parameters have changed */
  refresh() {
    if (this.isWaiting) {
      this.isOutdated = true;
    } else {
      this.send();
    }
  }

  send() {
    clearTimeout(this.timer);
    this.isOutdated = false;
    this.isWaiting = true;
    this.query = this.getQuery();
    vscode.postMessage({ type: "query", params: this.query });
  }
}

/** List that only draws the visible rows. `createRow` returns an element, and `updateRow` changes the row it shows. */
class VirtualList {
  count = 0;
  /** Elements, by position in the page */
  rows = [];

  constructor({ label, createRow, updateRow, onScroll }) {
    this.createRow = createRow;
    this.updateRow = updateRow;
    this.spacer = create("div");
    this.element = create("div", "list", { tabIndex: 0, role: "list", ariaLabel: label }, this.spacer);
    const onChange = () => {
      this.draw();
      onScroll?.();
    };
    this.element.addEventListener("scroll", onChange);
    new ResizeObserver(onChange).observe(this.element);
  }

  /** First row, and number of rows, including the margins */
  range() {
    const { scrollTop, clientHeight } = this.element;
    const first = Math.max(Math.floor(scrollTop / ROW_HEIGHT) - ROW_MARGIN, 0);
    return { first, count: Math.ceil(clientHeight / ROW_HEIGHT) + 2 * ROW_MARGIN + 1 };
  }

  setCount(count) {
    if (count !== this.count) {
      this.count = count;
      this.spacer.style.height = `${count * ROW_HEIGHT}px`;
    }
    this.draw();
  }

  draw() {
    const { first, count } = this.range();
    while (this.rows.length < count) {
      const row = this.createRow();
      row.setAttribute("role", "listitem");
      this.rows.push(row);
      this.element.append(row);
    }
    // Each element keeps the same row while scrolling, so that a button doesn't lose the focus
    this.rows.forEach((row, position) => {
      const size = this.rows.length;
      const index = first + ((((position - first) % size) + size) % size);
      row.hidden = index >= this.count || index >= first + count;
      if (!row.hidden) {
        row.style.top = `${index * ROW_HEIGHT}px`;
        row.setAttribute("aria-posinset", index + 1);
        row.setAttribute("aria-setsize", this.count);
        this.updateRow(row, index);
      }
    });
  }
}

/** `value` is a number, `"nan"`, `"inf"` or `"-inf"` */
function formatValue(value, isHex) {
  if (isHex && Number.isSafeInteger(value)) {
    const digits = Math.abs(value).toString(16).toUpperCase().padStart(2, "0");
    return `${value < 0 ? "-" : ""}0x${digits}`;
  }
  return String(value);
}
