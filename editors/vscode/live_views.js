const vscode = require("vscode");
const { describe, findDocument, isEnabled } = require("./live");
const { LiveInstances } = require("./live_instances");

const WATCHLIST = "jsfx-lint.watchlist";
const MEMORY = "jsfx-lint.memory";
const REPL = "jsfx-lint.repl";
const MENU_COMMAND = "jsfx-lint.selectWatchedInstance";
const CLEAR_COMMAND = "jsfx-lint.clearRepl";
const SHOW_COMMAND = "jsfx-lint.showLiveViews";
/** Page of each view, in `media/` */
const PAGES = {
  [WATCHLIST]: "watchlist",
  [MEMORY]: "memory",
  [REPL]: "repl",
};
/** Request that each view sends regularly. The REPL only has to know which instance will run the code. */
const REQUESTS = {
  [WATCHLIST]: "jsfx-lint/liveVariables",
  [MEMORY]: "jsfx-lint/liveMemory",
  [REPL]: "jsfx-lint/liveInstances",
};

/**
 * The views of the panel: the instances, and the watchlist, the memory view and the REPL, which are webviews. Their pages (in
 * `media/`) ask for the values each time they are ready to show them, so nothing is requested while they are hidden, as VS Code
 * destroys them. They show the last active JSFX file, even once it's hidden or closed.
 */
class LiveViews {
  /** @type {vscode.TextDocument | undefined} */
  document;
  /** Webviews, by ID */
  views = new Map();
  /** Address to show once the page of the memory view is loaded */
  pendingStart;
  visibilityChanged = new vscode.EventEmitter();
  onDidChangeVisibility = this.visibilityChanged.event;

  /** The parameters are the same as the ones of `LiveStatus`, except the last one */
  constructor(extensionUri, getClient, whenReady, liveStatus) {
    this.media = vscode.Uri.joinPath(extensionUri, "media");
    this.getClient = getClient;
    this.whenReady = whenReady;
    this.instances = new LiveInstances(liveStatus);
    this.findDocument();
    this.disposables = [
      this.visibilityChanged,
      this.instances,
      this.instances.view.onDidChangeVisibility(() => this.visibilityChanged.fire()),
      vscode.window.onDidChangeActiveTextEditor(() => this.findDocument()),
      ...Object.keys(PAGES).map((id) =>
        vscode.window.registerWebviewViewProvider(id, {
          resolveWebviewView: (view) => this.resolve(id, view),
        }),
      ),
      vscode.commands.registerCommand(MENU_COMMAND, async () => {
        await liveStatus.showMenu(this.findDocument());
        this.refresh();
      }),
      vscode.commands.registerCommand(CLEAR_COMMAND, () =>
        this.views.get(REPL)?.webview.postMessage({ type: "clear" }),
      ),
      vscode.commands.registerCommand(SHOW_COMMAND, async () => {
        // The views don't exist otherwise
        if (!isEnabled()) {
          vscode.window.showInformationMessage("Turn on live values first.");
          return;
        }
        await vscode.commands.executeCommand(`${WATCHLIST}.focus`);
      }),
    ];
  }

  dispose() {
    vscode.Disposable.from(...this.disposables).dispose();
  }

  findDocument() {
    this.document = findDocument(this.document) ?? this.document;
    return this.document;
  }

  /** Whether the user can see any of the views */
  isVisible() {
    return [this.instances.view, ...this.views.values()].some(({ visible }) => visible);
  }

  refresh() {
    this.instances.refresh();
    for (const view of this.views.values()) {
      view.webview.postMessage({ type: "refresh" });
    }
  }

  resolve(id, view) {
    const { webview } = view;
    this.views.set(id, view);
    view.onDidDispose(() => {
      if (this.views.get(id) === view) {
        this.views.delete(id);
      }
      this.visibilityChanged.fire();
    });
    view.onDidChangeVisibility(() => this.visibilityChanged.fire());
    webview.options = { enableScripts: true, localResourceRoots: [this.media] };
    webview.onDidReceiveMessage((message) => this.onMessage(id, view, message));
    webview.html = this.html(webview, PAGES[id]);
    this.visibilityChanged.fire();
  }

  async onMessage(id, view, message) {
    if (message.type === "query") {
      const response = await this.query(REQUESTS[id], message.params);
      view.description = response.description;
      view.webview.postMessage({ type: "response", ...response });
    } else if (message.type === "evaluate") {
      const result = await this.evaluate(message.params);
      view.webview.postMessage({ type: "evaluated", ...result });
      // Shows what the code changed
      this.refresh();
    } else if (message.type === "showMemory") {
      this.pendingStart = message.start;
      await vscode.commands.executeCommand(`${MEMORY}.focus`);
      this.sendStart();
    } else if (message.type === "ready" && id === MEMORY) {
      this.sendStart();
    } else if (message.type === "shown") {
      this.pendingStart = undefined;
    }
  }

  /** The page may not be loaded yet. The address is kept until it confirms that it's shown. */
  sendStart() {
    if (this.pendingStart !== undefined) {
      const message = { type: "show", start: this.pendingStart };
      this.views.get(MEMORY)?.webview.postMessage(message);
    }
  }

  /** Sends a request about the last active document. The response is `undefined` if it failed. */
  async send(method, params) {
    try {
      await this.whenReady();
      const client = this.getClient();
      const uri = client?.code2ProtocolConverter.asUri(this.document.uri);
      return await client?.sendRequest(method, { ...params, uri });
    } catch (error) {
      console.error(`jsfx-lint: ${method} failed`, error);
    }
  }

  /** Runs code in an instance. Returns `isOk`, and the `output`, which is the error if it failed. */
  async evaluate(params) {
    const live = this.findDocument() && (await this.send("jsfx-lint/liveEvaluate", params));
    if (!live) {
      return { isOk: false, output: "Language server not responding" };
    }
    if (!live.instance) {
      const output = "Not run: this effect is gone, or doesn't use the active file";
      return { isOk: false, output };
    }
    if (live.isBusy) {
      const output = "Not run: the effect is busy, e.g. with a menu open";
      return { isOk: false, output };
    }
    return live.result ?? { isOk: false, output: live.error };
  }

  /**
   * Returns the `result` of the server, or a `message` if it failed. If there is no instance, there is only a `reason`, as
   * `LiveInstances` already explains it. `isTemporary` is whether the previous values should stay visible.
   */
  async query(method, params) {
    if (!this.findDocument()) {
      return { reason: "No JSFX file open" };
    }
    let live = await this.send(method, params);
    if (live?.instances) {
      // Same choice as the server for the other requests
      const { isConnected, instances } = live;
      const instance = instances.find(({ isSelected }) => isSelected) ?? instances[0];
      live = { isConnected, instance, count: instances.length };
    }
    if (!live?.instance) {
      return { reason: describe(live && { ...live, instances: [] }).tooltip };
    }
    const { instance, count, result, isBusy, error } = live;
    return {
      // Only useful if there is a choice
      description: [count > 1 && instance.label, isBusy && "busy"].filter(Boolean).join(" — "),
      // Values of different effects can't be compared
      source: JSON.stringify(instance.instance),
      label: `${instance.name} — ${instance.label}`,
      result,
      message: isBusy ? undefined : error,
      isTemporary: isBusy,
    };
  }

  html(webview, name) {
    const uri = (file) => webview.asWebviewUri(vscode.Uri.joinPath(this.media, file));
    return `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; script-src ${webview.cspSource}">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="${uri("live.css")}">
</head>
<body>
<script src="${uri("icons.js")}"></script>
<script src="${uri("common.js")}"></script>
<script src="${uri(`${name}.js`)}"></script>
</body>
</html>`;
  }
}

module.exports = { LiveViews, SHOW_COMMAND };
