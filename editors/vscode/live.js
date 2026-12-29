const vscode = require("vscode");

const LIVE_VALUES_SETTING = "jsfx-lint.liveValues";
const RECOMPILE_SETTING = "jsfx-lint.recompileOnSave";
const MENU_COMMAND = "jsfx-lint.selectLiveInstance";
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

  /**
   * `getClient` returns `undefined` if the server is not running, and `whenReady` waits until it's started and has the current
   * settings.
   */
  constructor(getClient, whenReady, restart) {
    this.getClient = getClient;
    this.whenReady = whenReady;
    this.restart = restart;
    this.item = vscode.window.createStatusBarItem(
      "jsfx-lint.live",
      vscode.StatusBarAlignment.Right,
      100,
    );
    this.item.name = "JSFX+ Connection";
    this.item.command = MENU_COMMAND;
    const refresh = () => this.refresh();
    this.disposables = [
      this.item,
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
      console.error("jsfx-lint: could not list the running effects", error);
      return undefined;
    }
  }

  /** Any file can be included by an effect, so the language doesn't matter */
  onSave(document) {
    const isManual = this.saveReasons.get(document) === vscode.TextDocumentSaveReason.Manual;
    const client = this.getClient();
    const isOn = vscode.workspace.getConfiguration().get(RECOMPILE_SETTING) === true;
    // The code is often incomplete when it's saved automatically
    if (!isManual || !client || !isOn || !isEnabled() || document.uri.scheme !== "file") {
      return;
    }
    this.saved.add(client.code2ProtocolConverter.asUri(document.uri));
    clearTimeout(this.saveTimer);
    this.saveTimer = setTimeout(async () => {
      const uris = [...this.saved];
      this.saved.clear();
      try {
        const result = await this.recompile(uris, "none", null);
        // Compilation errors are in the status bar, as they are frequent
        this.showFailures(result, false);
      } catch (error) {
        console.error("jsfx-lint: could not recompile", error);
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

  /** Recompiles from the menu */
  async recompileManually(document, reset, instance) {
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
    this.item.tooltip = `${tooltip}\nClick for options.`;
    this.item.accessibilityInformation = { label: `JSFX+: ${tooltip}`, role: "button" };
    this.item.show();
  }

  async showMenu() {
    this.document = findDocument(this.document);
    const { document } = this;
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
      title: "JSFX+",
      placeHolder: "Choose the instance to watch, or an option",
    });
    try {
      await choice?.run();
    } catch (error) {
      showError(error);
    }
    await this.refresh();
  }

  menuItems(document, live) {
    const separator = (label) => ({ label, kind: vscode.QuickPickItemKind.Separator });
    const items = [];
    if (live?.instances.length) {
      const select = (instance) => async () => {
        const client = this.getClient();
        await client?.sendNotification("jsfx-lint/selectLiveInstance", {
          uri: client.code2ProtocolConverter.asUri(document.uri),
          instance,
        });
      };
      const current = (isCurrent) => (isCurrent ? "$(check) " : "");
      const isAll = !live.instances.some(({ isSelected }) => isSelected);
      items.push(
        separator(`Instances of ${fileName(document)}`),
        { label: `${current(isAll)}All instances`, run: select(null) },
        ...live.instances.map(({ instance, label, name, project, lastError, isSelected }) => ({
          label: current(isSelected) + withoutIcons(label),
          description: withoutIcons([name, project].filter(Boolean).join(" — ")),
          detail: lastError ? `$(error) ${withoutIcons(lastError)}` : undefined,
          run: select(instance),
        })),
        ...this.recompileItems(document, live),
      );
    }
    items.push(separator("Options"));
    if (live) {
      items.push({
        label: "$(refresh) Refresh",
        // Otherwise, the item explains why there is nothing to choose
        detail: live.instances.length ? undefined : describe(live).tooltip,
        run: () => this.showMenu(),
      });
    }
    const isOn = isEnabled();
    items.push(
      {
        label: isOn ? "$(debug-disconnect) Turn Off Live Values" : "$(plug) Turn On Live Values",
        detail: isOn
          ? "REAPER stops listening for connections, including the ones of other editors"
          : "REAPER listens for connections from this computer, within a few seconds",
        run: () =>
          vscode.workspace
            .getConfiguration()
            .update(LIVE_VALUES_SETTING, !isOn, vscode.ConfigurationTarget.Global),
      },
      {
        label: "$(output) Show Log",
        run: () => this.getClient()?.outputChannel.show(),
      },
      {
        label: "$(debug-restart) Restart Language Server",
        run: () => this.restart(),
      },
      {
        label: "$(gear) Open Settings",
        run: () => vscode.commands.executeCommand("workbench.action.openSettings", "jsfx-lint"),
      },
    );
    // There is no log without a server
    return this.getClient() ? items : items.filter(({ label }) => label !== "$(output) Show Log");
  }

  /** For the selected instance, or else all of them */
  recompileItems(document, live) {
    const selected = live.instances.find(({ isSelected }) => isSelected);
    const target = selected ? selected.label : countInstances(live.instances.length);
    const recompile = (reset) => () =>
      this.recompileManually(document, reset, selected?.instance ?? null);
    const notes = document.isDirty ? ", without the unsaved changes" : "";
    const items = [
      { label: withoutIcons(`Recompile ${target}`), kind: vscode.QuickPickItemKind.Separator },
      {
        label: "$(sync) Recompile",
        detail: `Same as saving in the IDE of REAPER${notes}`,
        run: recompile("none"),
      },
      {
        label: "$(clear-all) Recompile and Clear Variables",
        detail: `Also clears the memory and runs @init again, but keeps the sliders${notes}`,
        run: recompile("variables"),
      },
      {
        label: "$(discard) Recompile and Reset Everything",
        detail: `Also resets the sliders and the config: options, which changes the project${notes}`,
        run: async () => {
          const reset = "Reset";
          const choice = await vscode.window.showWarningMessage(
            `Reset the sliders, config: options, variables and memory of ${target}?`,
            { modal: true, detail: "This changes the project that is open in REAPER." },
            reset,
          );
          if (choice === reset) {
            await recompile("all")();
          }
        },
      },
    ];
    const failed = findError(live);
    if (failed?.errorLocation) {
      items.push({
        label: `$(error) ${GO_TO_ERROR}`,
        detail: withoutIcons(failed.lastError),
        run: () => this.goToError(failed.errorLocation),
      });
    }
    return items;
  }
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

/** `live` is the response of the server, see `LiveStatus.list` */
function describe(live) {
  if (live === undefined) {
    return { text: "$(error) JSFX+", tooltip: "The language server is not responding." };
  }
  if (live === null) {
    return { text: "$(circle-slash) JSFX+", tooltip: "Live values are turned off." };
  }
  if (!live.isConnected) {
    return {
      text: "$(debug-disconnect) JSFX+",
      tooltip:
        "Not connected. REAPER must be running with JSFX+ enabled, without any dialog open. " +
        "It can take a few seconds after live values are turned on.",
    };
  }
  const { instances } = live;
  if (!instances.length) {
    return {
      text: "$(plug) JSFX+",
      tooltip: "Connected. This file is not used by any effect in REAPER.",
    };
  }
  const selected = instances.find(({ isSelected }) => isSelected);
  const failed = findError(live);
  const count = countInstances(instances.length);
  const text = selected ? withoutIcons(shorten(selected.label)) : count;
  const lines = [
    selected
      ? `Connected. Watching ${[selected.label, selected.project].filter(Boolean).join(" — ")} (${count} in total).`
      : `Connected. Watching all instances (${instances.length}).`,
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

function isEnabled() {
  return vscode.workspace.getConfiguration().get(LIVE_VALUES_SETTING) === true;
}

module.exports = { LIVE_VALUES_SETTING, LiveStatus };
