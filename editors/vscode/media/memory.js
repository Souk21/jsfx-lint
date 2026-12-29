const DELAY = 100;
/** Added for the longest graph, as REAPER can't do anything else while it writes the values */
const MAX_EXTRA_DELAY = 900;
/** Limit of a request */
const MAX_GRAPH_LENGTH = 65536;
/** Elements can't be much taller in Chromium */
const MAX_ROWS = 500_000;
/** Of the labels and of the space around them */
const LABEL_HEIGHT = 16;

const state = {
    start: "0",
    length: "256",
    isGmem: false,
    isHex: false,
    isGraph: false,
    ...vscode.getState(),
};
/** Last result: `{ address, length, offset, values, namespace, isGmem }`, or `undefined` if there is nothing to show */
let memory;
/** Expression of `memory`, for the names */
let shownStart = "";
let previous;
let source;
/** Position of the mouse on the graph, in pixels from its left */
let mouseX;

const start = field("Start", "start", "Address, e.g. buf + 16*i");
const length = field("Length", "length", "Number of values, e.g. size*2");
const gmem = toggle("gmem", "isGmem", "Show gmem[], from this address");
const hex = toggle("0x", "isHex", "Hexadecimal");
const graph = toggle(createIcon("graph-line"), "isGraph", "Graph");
const message = create("div", "message", { role: "status", hidden: true });
const list = new VirtualList({
    label: "Memory",
    createRow: () =>
        create(
            "div",
            "row",
            {},
            create("span", "name"),
            create("span", "value"),
            create("span", "address", { title: "Address" }),
        ),
    updateRow,
    // The values that are not known yet
    onScroll: () => poller?.refresh(),
});
const canvas = create("canvas", "", { role: "img" });
const tooltip = create("div", "tooltip", { hidden: true });
const plot = create("div", "graph", {}, canvas, tooltip);
const content = create("div", "content", { hidden: true }, list.element, plot);
document.body.append(
    create(
        "div",
        "toolbar",
        {},
        start.label,
        length.label,
        create(
            "div",
            "toggles",
            {},
            gmem.button,
            hex.button,
            graph.button,
        ),
    ),
    message,
    content,
);
updateMode();

canvas.addEventListener("pointermove", (event) => {
    mouseX = event.offsetX;
    drawGraph();
});
canvas.addEventListener("pointerleave", () => {
    mouseX = undefined;
    drawGraph();
});
new ResizeObserver(drawGraph).observe(plot);

const poller = new Poller({
    getQuery,
    getDelay: () =>
        DELAY +
        (state.isGraph
            ? (MAX_EXTRA_DELAY * (memory?.values.length ?? 0)) /
              MAX_GRAPH_LENGTH
            : 0),
    onResponse,
    onMessage(data) {
        if (data.type === "show") {
            start.input.value = data.start;
            // It's the address of a variable
            state.isGmem = false;
            gmem.set(false);
            list.element.scrollTop = 0;
            save("start", data.start);
            vscode.postMessage({ type: "shown" });
        }
    },
});
vscode.postMessage({ type: "ready" });
poller.send();

function field(text, key, placeholder) {
    const input = create("input", "", {
        type: "text",
        placeholder,
        title: placeholder,
        value: state[key],
        spellcheck: false,
    });
    input.addEventListener("input", () => save(key, input.value));
    return { input, label: create("label", "field", {}, text, input) };
}

/** Button that stays pressed, like the options of the search in VS Code */
function toggle(content, key, title) {
    const button = create(
        "button",
        "toggle",
        { type: "button", title, ariaLabel: title },
        content,
    );
    const set = (isPressed) => button.setAttribute("aria-pressed", isPressed);
    set(state[key]);
    button.addEventListener("click", () => {
        set(!state[key]);
        save(key, !state[key]);
        updateMode();
    });
    return { button, set };
}

function save(key, value) {
    state[key] = value;
    vscode.setState(state);
    poller.refresh();
}

function updateMode() {
    // Graphs have no use for it
    hex.button.disabled = state.isGraph;
    list.element.hidden = state.isGraph;
    plot.hidden = !state.isGraph;
    draw();
}

function getQuery() {
    const range = list.range();
    const { offset, count } = state.isGraph
        ? { offset: 0, count: MAX_GRAPH_LENGTH }
        : { offset: range.first, count: range.count };
    return {
        start: state.start,
        length: state.length,
        isGmem: state.isGmem,
        offset,
        count,
    };
}

function onResponse(
    { result, message: text, isTemporary, source: newSource },
    query,
) {
    if (result) {
        const isSame =
            source === newSource &&
            memory?.address === result.address &&
            memory.isGmem === query.isGmem &&
            memory.namespace === result.namespace;
        previous = isSame ? memory : undefined;
        source = newSource;
        memory = { ...result, isGmem: query.isGmem };
        shownStart = query.start.trim();
    } else if (!isTemporary) {
        memory = undefined;
    }
    content.classList.toggle("is-old", !result);
    content.hidden = !memory;
    setText(message, text ?? (memory ? note(memory) : ""));
    message.hidden = !message.textContent;
    draw();
}

function note({ isInitPending, length: size, isGmem, namespace }) {
    const max = state.isGraph ? MAX_GRAPH_LENGTH : MAX_ROWS;
    const notes = [];
    if (isGmem) {
        notes.push(
            namespace === null
                ? "Default namespace"
                : `Namespace: ${namespace}`,
        );
    }
    if (isInitPending) {
        notes.push("@init has not run yet");
    }
    if (size > max) {
        notes.push(
            `First ${max.toLocaleString("en")} values`,
        );
    }
    return notes.join(" · ");
}

function draw() {
    if (state.isGraph) {
        drawGraph();
    } else {
        list.setCount(Math.min(memory?.length ?? 0, MAX_ROWS));
    }
}

/** Anything more complicated than a variable is in parentheses. `last` is for a range. */
function nameOf(index, last = index) {
    if (memory.isGmem) {
        // `gmem` has no address, so the index is the one to use in the code
        index += memory.address;
        last += memory.address;
        return `gmem[${index === last ? index : `${index}–${last}`}]`;
    }
    const name = /^[\w.]*$/.test(shownStart) ? shownStart : `(${shownStart})`;
    return `${name}[${index === last ? index : `${index}–${last}`}]`;
}

/** Returns `undefined` if it's not known yet, and `null` if the memory is not allocated */
function valueAt(result, index) {
    return result?.values[index - result.offset];
}

function updateRow(row, index) {
    const [name, value, address] = row.children;
    const current = valueAt(memory, index);
    const old = valueAt(previous, index);
    const text =
        current === undefined
            ? ""
            : current === null
              ? "<0>"
              : formatValue(current, state.isHex);
    setText(name, nameOf(index));
    name.title = name.textContent;
    setText(value, text);
    value.title =
        current === null ? "Not allocated, so effects read it as 0" : text;
    value.classList.toggle("none", current === null);
    value.classList.toggle(
        "is-changed",
        current !== undefined && old !== undefined && current !== old,
    );
    // Already in the name
    address.hidden = memory.isGmem;
    setText(address, String(memory.address + index));
}

/**
 * Lowest and highest values for each column of pixels, or for each value if there are less of them. They are infinite if
 * there are no finite values.
 */
function findPeaks(values, width) {
    const count = Math.min(Math.max(Math.floor(width), 1), values.length);
    return Array.from({ length: count }, (_, idx) => {
        const first = Math.floor((idx * values.length) / count);
        const end = Math.floor(((idx + 1) * values.length) / count);
        let min = Infinity;
        let max = -Infinity;
        for (let i = first; i < end; i++) {
            const value = values[i] ?? 0;
            if (Number.isFinite(value)) {
                min = Math.min(min, value);
                max = Math.max(max, value);
            }
        }
        return { first, last: end - 1, min, max };
    });
}

/** The scale always fits the values */
function drawGraph() {
    const { clientWidth: width, clientHeight: height } = plot;
    if (!state.isGraph || !memory || !width || !height) {
        return;
    }
    const ratio = window.devicePixelRatio;
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    const context = canvas.getContext("2d");
    context.scale(ratio, ratio);
    const style = getComputedStyle(document.body);
    const color = (name) =>
        style.getPropertyValue(`--vscode-${name}`) || style.color;
    const muted = color("descriptionForeground");
    context.font = `11px ${style.fontFamily}`;
    context.textBaseline = "middle";
    context.fillStyle = muted;

    const peaks = findPeaks(memory.values, width);
    let min = Infinity;
    let max = -Infinity;
    for (const peak of peaks) {
        min = Math.min(min, peak.min);
        max = Math.max(max, peak.max);
    }
    tooltip.hidden = true;
    if (min > max) {
        context.fillText("No finite values", 0, LABEL_HEIGHT / 2);
        canvas.ariaLabel = "Graph without finite values";
        return;
    }
    const label = (value) => String(Number(value.toPrecision(10)));
    canvas.ariaLabel = `Graph of ${nameOf(0, memory.values.length - 1)}, from ${label(min)} to ${label(max)}`;

    const top = LABEL_HEIGHT;
    const bottom = height - LABEL_HEIGHT;
    // Halved so that the range can't overflow
    const range = max / 2 - min / 2;
    const toY = (value) =>
        range > 0
            ? top + ((max / 2 - value / 2) / range) * (bottom - top)
            : (top + bottom) / 2;
    const toX = (idx) =>
        peaks.length > 1
            ? 1 + (idx * (width - 2)) / (peaks.length - 1)
            : width / 2;
    const drawLine = (x1, y1, x2, y2, strokeStyle) => {
        context.strokeStyle = strokeStyle;
        context.lineWidth = 1;
        context.beginPath();
        context.moveTo(x1, y1);
        context.lineTo(x2, y2);
        context.stroke();
    };
    context.fillText(label(max), 0, top / 2);
    if (range > 0) {
        context.fillText(label(min), 0, height - LABEL_HEIGHT / 2);
    }
    if (min < 0 && max > 0) {
        const y = Math.round(toY(0)) + 0.5;
        context.globalAlpha = 0.5;
        drawLine(0, y, width, y, muted);
        context.globalAlpha = 1;
    }

    const lineColor = color("charts-blue");
    context.strokeStyle = context.fillStyle = lineColor;
    context.lineWidth = 1.5;
    context.lineJoin = "round";
    context.beginPath();
    const isFinite = (peak) => peak !== undefined && peak.min <= peak.max;
    peaks.forEach((peak, idx) => {
        if (!isFinite(peak)) {
            return;
        }
        const x = toX(idx);
        if (isFinite(peaks[idx - 1])) {
            context.lineTo(x, toY(peak.max));
        } else {
            context.moveTo(x, toY(peak.max));
        }
        if (peak.min !== peak.max) {
            context.lineTo(x, toY(peak.min));
        } else if (!isFinite(peaks[idx - 1]) && !isFinite(peaks[idx + 1])) {
            // A line needs two points
            context.fillRect(x - 1.5, toY(peak.max) - 1.5, 3, 3);
        }
    });
    context.stroke();

    if (mouseX === undefined) {
        return;
    }
    const position =
        peaks.length > 1
            ? ((mouseX - 1) / (width - 2)) * (peaks.length - 1)
            : 0;
    const idx = Math.min(Math.max(Math.round(position), 0), peaks.length - 1);
    const peak = peaks[idx];
    const x = toX(idx);
    drawLine(x, top, x, bottom, muted);
    let text = "no finite values";
    if (isFinite(peak)) {
        context.fillStyle = lineColor;
        for (const value of new Set([peak.min, peak.max])) {
            context.beginPath();
            context.arc(x, toY(value), 3, 0, 2 * Math.PI);
            context.fill();
        }
        text =
            peak.min === peak.max
                ? String(peak.min)
                : `${peak.min} to ${peak.max}`;
    } else if (peak.first === peak.last) {
        text = String(memory.values[peak.first]);
    }
    tooltip.textContent = `${nameOf(peak.first, peak.last)} = ${text}`;
    tooltip.hidden = false;
    // On the side that has more space
    const left = x < width / 2 ? x + 8 : x - 8 - tooltip.offsetWidth;
    tooltip.style.left = `${Math.max(Math.min(left, width - tooltip.offsetWidth), 0)}px`;
    tooltip.style.top = `${top}px`;
}
