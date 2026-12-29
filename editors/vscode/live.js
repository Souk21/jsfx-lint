const vscode = require("vscode");

const LIVE_VALUES_SETTING = "jsfx-plus.liveValues";
const ON_SAVE_SETTING = "jsfx-plus.onSave";
/** Replaced by the previous one. It was a boolean. */
const OLD_ON_SAVE_SETTING = "jsfx-plus.recompileOnSave";
/** What the server resets, for each value of the setting. Nothing is recompiled for the other ones. */
const ON_SAVE_RESETS = new Map([
  ["recompile", "none"],
  ["clearVariables", "variables"],
  ["resetEverything", "all"],
]);
const MENU_COMMAND = "jsfx-plus.selectLiveInstance";
/** The state of REAPER can only be polled. Longer than the delay before the server tries again a REAPER that didn't respond. */
const POLL_DELAY = 6000;
const MAX_LABEL_LENGTH = 40;
/** Files that are saved together are only recompiled once */
const SAVE_DELAY = 50;
const GO_TO_ERROR = "Go to Error";

/** Item of the status bar that shows the connection with JSFX+, and its menu. Also recompiles the effects that are saved. */
class LiveStatus {
  /** @type {vscode.TextDocument | undefined} */
  document;
  timer;
  /** Only the response to the last request is shown */
  lastRefresh = 0;
  /** Why the documents that are being saved are, by document */
  saveReasons = new WeakMap();
  /** URIs of the files to recompile */
  saved = new Set();
  saveTimer;
  selectionChanged = new vscode.EventEmitter();
  /** When the user chooses another instance */
  onDidSelect = this.selectionChanged.event;

  /**
   * `getClient` returns `undefined` if the server is not running, and `whenReady` waits until it's started and has the current
   * settings.
   */
  constructor(getClient, whenReady, restart) {
    this.getClient = getClient;
    this.whenReady = whenReady;
    this.restart = restart;
    this.item = vscode.window.createStatusBarItem(
      "jsfx-plus.live",
      vscode.StatusBarAlignment.Right,
      100,
    );
    this.item.name = "JSFX+ Connection";
    this.item.command = MENU_COMMAND;
    const refresh = () => this.refresh();
    this.disposables = [
      this.item,
      this.selectionChanged,
      vscode.window.onDidChangeActiveTextEditor(refresh),
      vscode.window.onDidChangeVisibleTextEditors(refresh),
      vscode.window.onDidChangeWindowState(refresh),
      // The language may have changed
      vscode.workspace.onDidOpenTextDocument(refresh),
      vscode.workspace.onWillSaveTextDocument(({ document, reason }) =>
        this.saveReasons.set(document, reason),
      ),
      vscode.workspace.onDidSaveTextDocument((document) => this.onSave(document)),
      vscode.commands.registerCommand(MENU_COMMAND, () => this.showMenu()),
    ];
  }

  dispose() {
    this.lastRefresh++;
    clearTimeout(this.timer);
    clearTimeout(this.saveTimer);
    vscode.Disposable.from(...this.disposables).dispose();
  }

  /** Updates the item, then does it again regularly while the window is focused */
  async refresh() {
    const refresh = ++this.lastRefresh;
    clearTimeout(this.timer);
    this.document = findDocument(this.document);
    if (!this.document) {
      this.item.hide();
      return;
    }
    if (!isEnabled()) {
      this.show(null);
      return;
    }
    if (!vscode.window.state.focused) {
      return;
    }
    const live = await this.list(this.document, true);
    if (refresh === this.lastRefresh) {
      this.show(live);
      this.timer = setTimeout(() => this.refresh(), POLL_DELAY);
    }
  }

  /** Returns `undefined` if the server doesn't respond, and `null` if live values are disabled */
  async list(document, isBackground) {
    await this.whenReady();
    const client = this.getClient();
    if (!client) {
      return undefined;
    }
    const uri = client.code2ProtocolConverter.asUri(document.uri);
    try {
      return await client.sendRequest("jsfx-lint/liveInstances", { uri, isBackground });
    } catch (error) {
      console.error("jsfx-plus: could not list the running effects", error);
      return undefined;
    }
  }

  /** Any file can be included by an effect, so the language doesn't matter */
  onSave(document) {
    const isManual = this.saveReasons.get(document) === vscode.TextDocumentSaveReason.Manual;
    const client = this.getClient();
    // The code is often incomplete when it's saved automatically
    if (!isManual || !client || !onSaveReset() || !isEnabled() || document.uri.scheme !== "file") {
      return;
    }
    this.saved.add(client.code2ProtocolConverter.asUri(document.uri));
    clearTimeout(this.saveTimer);
    this.saveTimer = setTimeout(async () => {
      const uris = [...this.saved];
      this.saved.clear();
      // The setting may have just changed
      const reset = onSaveReset();
      if (!reset) {
        return;
      }
      try {
        const result = await this.recompile(uris, reset, null);
        // Compilation errors are in the status bar, as they are frequent
        this.showFailures(result, false);
      } catch (error) {
        console.error("jsfx-plus: could not recompile", error);
      }
      await this.refresh();
    }, SAVE_DELAY);
  }

  /** Recompiles all the instances that use these files if `instance` is `null`. Throws if the server doesn't respond. */
  async recompile(uris, reset, instance) {
    await this.whenReady();
    const client = this.getClient();
    if (!client) {
      throw new Error("The language server is not running.");
    }
    const result = await client.sendRequest("jsfx-lint/recompile", { uris, reset, instance });
    const count = result?.instances.filter(({ error, failure }) => !error && !failure).length;
    if (count) {
      const text = `JSFX+: recompiled ${countInstances(count)}`;
      vscode.window.setStatusBarMessage(text, 3000);
    }
    return result;
  }

  /** Shows only this instance, or all of them if it's `null` */
  async select(document, instance) {
    const client = this.getClient();
    await client?.sendNotification("jsfx-lint/selectLiveInstance", {
      uri: client.code2ProtocolConverter.asUri(document.uri),
      instance,
    });
    this.selectionChanged.fire();
  }

  /** Recompiles from the menu or the view of the instances. `target` describes what is recompiled. */
  async recompileManually(document, reset, instance, target) {
    if (reset === "all" && !(await confirmReset(target))) {
      return;
    }
    const uri = this.getClient()?.code2ProtocolConverter.asUri(document.uri);
    const result = await this.recompile([uri], reset, instance);
    if (result?.instances.length) {
      this.showFailures(result, true);
    } else {
      vscode.window.showWarningMessage(
        result?.isConnected
          ? "JSFX+: this effect is not running anymore."
          : "JSFX+: REAPER did not respond.",
      );
    }
  }

  /** Not awaited, as messages stay open until the user closes them */
  showFailures(result, withErrors) {
    const failed = result?.instances.filter(
      ({ error, failure }) => failure || (withErrors && error),
    );
    if (!failed?.length) {
      return;
    }
    const [{ label, failure, error, errorLocation, isReplaced }] = failed;
    const others = failed.length > 1 ? ` (and ${failed.length - 1} more)` : "";
    const note = failure || isReplaced ? "" : ". The previous version is still running.";
    const actions = errorLocation ? [GO_TO_ERROR] : [];
    vscode.window
      .showWarningMessage(`JSFX+: ${label}${others}: ${failure ?? error}${note}`, ...actions)
      .then((choice) => choice && this.goToError(errorLocation))
      .then(undefined, showError);
  }

  async goToError({ uri, line }) {
    const document = await vscode.workspace.openTextDocument(vscode.Uri.parse(uri));
    // The file may have changed since
    const { range } = document.lineAt(Math.min(line, document.lineCount - 1));
    await vscode.window.showTextDocument(document, {
      selection: new vscode.Range(range.start, range.start),
    });
  }

  show(live) {
    const { text, tooltip } = describe(live);
    this.item.text = text;
    this.item.tooltip = tooltip;
    this.item.accessibilityInformation = { label: `JSFX+: ${tooltip}`, role: "button" };
    this.item.show();
  }

  /** For the current document by default */
  async showMenu(target) {
    this.document = findDocument(this.document);
    const document = target ?? this.document;
    if (!document) {
      vscode.window.showInformationMessage("Open a JSFX file first.");
      return;
    }
    const items = this.list(document, false).then((live) => {
      if (document === this.document) {
        this.show(live);
      }
      return this.menuItems(document, live);
    });
    const choice = await vscode.window.showQuickPick(items, {
      title: "JSFX+ Options",
      matchOnDescription: true,
      placeHolder: "Choose the instance to watch, or an option",
    });
    try {
      await choice?.run();
    } catch (error) {
      showError(error);
    }
    await this.refresh();
  }

  /** All the items are on one line, without icons before their label, so that they are aligned */
  menuItems(document, live) {
    const separator = (label) => ({ label, kind: vscode.QuickPickItemKind.Separator });
    const items = [];
    if (live?.instances.length) {
      const current = (isCurrent) => (isCurrent ? " $(check)" : "");
      const isAll = !live.instances.some(({ isSelected }) => isSelected);
      items.push(
        separator(`Instances of ${fileName(document)}`),
        { label: `All instances${current(isAll)}`, run: () => this.select(document, null) },
        ...live.instances.map(({ instance, label, name, project, lastError, isSelected }) => ({
          label: withoutIcons(label) + current(isSelected),
          description:
            withoutIcons([name, project].filter(Boolean).join(" — ")) +
            (lastError ? ` $(error) ${withoutIcons(lastError)}` : ""),
          run: () => this.select(document, instance),
        })),
        ...this.recompileItems(document, live),
      );
    }
    items.push(separator("Options"));
    if (live) {
      items.push(
        {
          label: "Show Panel",
          description: "Instances, watchlist, memory and REPL",
          run: () => vscode.commands.executeCommand("jsfx-plus.showLiveViews"),
        },
        {
          label: "Refresh",
          // Otherwise, the item explains why there is nothing to choose
          description: describe(live).summary,
          run: () => this.showMenu(document),
        },
      );
    }
    const isOn = isEnabled();
    items.push({
      label: isOn ? "Turn Off Live Values" : "Turn On Live Values",
      description: isOn
        ? "REAPER stops listening for connections, even from other editors"
        : "REAPER listens for connections from this computer",
      run: () =>
        vscode.workspace
          .getConfiguration()
          .update(LIVE_VALUES_SETTING, !isOn, vscode.ConfigurationTarget.Global),
    });
    // There is no log without a server
    if (this.getClient()) {
      items.push({ label: "Show Log", run: () => this.getClient()?.outputChannel.show() });
    }
    items.push(
      { label: "Restart Language Server", run: () => this.restart() },
      {
        label: "Open Settings",
        run: () => vscode.commands.executeCommand("workbench.action.openSettings", "jsfx-plus"),
      },
    );
    return items;
  }

  /** For the selected instance, or else all of them */
  recompileItems(document, live) {
    const selected = live.instances.find(({ isSelected }) => isSelected);
    const target = selected ? selected.label : countInstances(live.instances.length);
    const recompile = (reset) => () =>
      this.recompileManually(document, reset, selected?.instance ?? null, target);
    const notes = document.isDirty ? " (without unsaved changes)" : "";
    const items = [
      {
        label: withoutIcons(`Recompile ${target}${notes}`),
        kind: vscode.QuickPickItemKind.Separator,
      },
      {
        label: "Recompile",
        description: "Same as saving in the IDE of REAPER",
        run: recompile("none"),
      },
      {
        label: "Recompile and Clear Variables",
        description: "Also clears the memory and runs @init again",
        run: recompile("variables"),
      },
      {
        label: "Recompile and Reset Everything",
        description: "Also resets the sliders and config: options",
        run: recompile("all"),
      },
    ];
    const failed = findError(live);
    if (failed?.errorLocation) {
      items.push({
        label: GO_TO_ERROR,
        description: withoutIcons(failed.lastError),
        run: () => this.goToError(failed.errorLocation),
      });
    }
    return items;
  }
}

async function confirmReset(target) {
  const reset = "Reset";
  const choice = await vscode.window.showWarningMessage(
    `Reset the sliders, config: options, variables and memory of ${target}?`,
    { modal: true, detail: "This changes the project that is open in REAPER." },
    reset,
  );
  return choice === reset;
}

/**
 * Returns the JSFX document of the active editor, or else the previous one if it's still visible, e.g. when the active editor is
 * the log.
 */
function findDocument(previous) {
  const isJsfx = (document) =>
    document?.languageId === "jsfx" && ["file", "untitled"].includes(document.uri.scheme);
  const active = vscode.window.activeTextEditor?.document;
  if (isJsfx(active)) {
    return active;
  }
  const visible = vscode.window.visibleTextEditors.map(({ document }) => document);
  return visible.find((document) => document === previous && isJsfx(document));
}

/**
 * `live` is the response of the server, see `LiveStatus.list`. `summary` is a short explanation, if it's connected to nothing.
 */
function describe(live) {
  if (live === undefined) {
    return { text: "$(error) JSFX+", tooltip: "Language server not responding" };
  }
  if (live === null) {
    return { text: "$(circle-slash) JSFX+", tooltip: "Live values are off" };
  }
  if (!live.isConnected) {
    return {
      text: "$(debug-disconnect) JSFX+",
      summary: "Not connected: REAPER is closed, blocked by a dialog, or without JSFX+",
      tooltip: "Not connected to REAPER",
    };
  }
  const { instances } = live;
  if (!instances.length) {
    return {
      text: "$(plug) JSFX+",
      summary: "This file is not running in REAPER",
      tooltip: "This file is not running in REAPER",
    };
  }
  const selected = instances.find(({ isSelected }) => isSelected);
  const failed = findError(live);
  const count = countInstances(instances.length);
  const text = selected ? withoutIcons(shorten(selected.label)) : count;
  const lines = [
    selected
      ? [selected.label, selected.project].filter(Boolean).join(" — ")
      : `${count} in REAPER`,
  ];
  if (failed) {
    lines.push(`Error in ${failed.label}: ${failed.lastError}`);
  }
  return {
    text: `$(${failed ? "warning" : "plug"}) JSFX+: ${text}`,
    tooltip: lines.join("\n"),
  };
}

/** Returns an instance with an error: the selected one, or else any of them */
function findError({ instances }) {
  const selected = instances.find(({ isSelected }) => isSelected);
  return (selected ? [selected] : instances).find(({ lastError }) => lastError);
}

function countInstances(count) {
  return count === 1 ? "1 instance" : `${count} instances`;
}

function showError(error) {
  vscode.window.showErrorMessage(`JSFX+: ${error?.message ?? error}`);
}

function shorten(text) {
  const chars = [...text];
  return chars.length > MAX_LABEL_LENGTH
    ? `${chars.slice(0, MAX_LABEL_LENGTH - 1).join("")}…`
    : text;
}

/** `$(name)` is an icon in the items of a list and in the status bar, but tracks can have any name */
function withoutIcons(text) {
  return text.replaceAll("$(", "$\u200b(");
}

function fileName(document) {
  return document.uri.path.split("/").pop();
}

/** Returns `undefined` if nothing should be recompiled when a file is saved */
function onSaveReset() {
  const configuration = vscode.workspace.getConfiguration();
  const isSet = configuration.inspect(ON_SAVE_SETTING)?.globalValue !== undefined;
  if (!isSet && configuration.get(OLD_ON_SAVE_SETTING) === false) {
    return undefined;
  }
  return ON_SAVE_RESETS.get(configuration.get(ON_SAVE_SETTING));
}

function isEnabled() {
  return vscode.workspace.getConfiguration().get(LIVE_VALUES_SETTING) === true;
}

module.exports = {
  LIVE_VALUES_SETTING,
  LiveStatus,
  POLL_DELAY,
  countInstances,
  describe,
  findDocument,
  findError,
  isEnabled,
  shorten,
  showError,
  withoutIcons,
};
