const vscode = require("vscode");
const { POLL_DELAY, describe, findDocument, isEnabled, shorten, withoutIcons } = require("./live");

const TRANSPORT_SETTING = "jsfx-plus.statusBar.transport";
const PLAY_COMMAND = "jsfx-plus.play";
const STOP_COMMAND = "jsfx-plus.stop";
const TOGGLE_COMMAND = "jsfx-plus.togglePlay";
/** The state that is returned by an action may not be up to date */
const CHECK_DELAY = 300;

/**
 * Buttons of the status bar, and commands, that control the transport of REAPER. They use the project of the instance that is shown
 * in the views, or else the active one.
 */
class LiveTransport {
  /** @type {vscode.TextDocument | undefined} */
  document;
  timer;
  /** Only the response to the last request is shown */
  lastRequest = 0;

  /** The first parameters are the same as the ones of `LiveStatus` */
  constructor(getClient, whenReady, liveViews) {
    this.getClient = getClient;
    this.whenReady = whenReady;
    this.liveViews = liveViews;
    this.playItem = createItem("play", "JSFX+ Play", PLAY_COMMAND, 99);
    this.stopItem = createItem("stop", "JSFX+ Stop", STOP_COMMAND, 98);
    const refresh = () => this.refresh();
    this.disposables = [
      this.playItem,
      this.stopItem,
      vscode.window.onDidChangeActiveTextEditor(refresh),
      vscode.window.onDidChangeVisibleTextEditors(refresh),
      vscode.window.onDidChangeWindowState(refresh),
      // The language may have changed
      vscode.workspace.onDidOpenTextDocument(refresh),
      liveViews.onDidChangeVisibility(refresh),
      vscode.commands.registerCommand(PLAY_COMMAND, () => this.run("play")),
      vscode.commands.registerCommand(STOP_COMMAND, () => this.run("stop")),
      vscode.commands.registerCommand(TOGGLE_COMMAND, () => this.run("toggle")),
    ];
  }

  dispose() {
    this.lastRequest++;
    clearTimeout(this.timer);
    vscode.Disposable.from(...this.disposables).dispose();
  }

  /** Updates the buttons, then does it again regularly while the window is focused */
  async refresh() {
    const request = ++this.lastRequest;
    clearTimeout(this.timer);
    this.document = findDocument(this.document);
    const isShown = isEnabled() && hasButtons();
    if (!isShown || !(this.document || this.liveViews.isVisible())) {
      this.show(undefined);
      return;
    }
    if (!vscode.window.state.focused) {
      return;
    }
    let live;
    try {
      live = await this.send({ action: "status", isBackground: true });
    } catch (error) {
      console.error("jsfx-plus: could not get the state of the transport", error);
    }
    if (request === this.lastRequest) {
      // The previous state is kept while an effect is busy
      if (!live?.isBusy) {
        this.show(live?.state);
      }
      this.timer = setTimeout(() => this.refresh(), POLL_DELAY);
    }
  }

  /** Returns `undefined` if the server is not running, and `null` if live values are disabled */
  async send(params) {
    await this.whenReady();
    const client = this.getClient();
    const document = this.liveViews.findDocument();
    const uri = document && client?.code2ProtocolConverter.asUri(document.uri);
    return client?.sendRequest("jsfx-lint/liveTransport", { ...params, uri });
  }

  async run(action) {
    if (!isEnabled()) {
      vscode.window.showInformationMessage("Turn on live values first.");
      return;
    }
    // Ignores the requests that were sent before
    this.lastRequest++;
    clearTimeout(this.timer);
    try {
      let live = await this.send({ action });
      if (live?.needsConfirmation) {
        if (!(await confirmStop(live.state))) {
          return;
        }
        live = await this.send({ action: "stop", canStopRecording: true });
      }
      const failure = findFailure(live);
      if (failure) {
        vscode.window.showWarningMessage(`JSFX+: ${failure}`);
      }
    } catch (error) {
      vscode.window.showErrorMessage(`JSFX+: ${error?.message ?? error}`);
    } finally {
      clearTimeout(this.timer);
      this.timer = setTimeout(() => this.refresh(), CHECK_DELAY);
    }
  }

  /** `state` is the one of the server. The buttons are hidden without it. */
  show(state) {
    const { isPlaying, isPaused, isRecording, project } = state ?? {};
    const canPlay = !!state && !isPlaying;
    const canStop = !!(isPlaying || isPaused || isRecording);
    const target = project ? `“${withoutIcons(shorten(project))}” in REAPER` : "REAPER";
    update(this.playItem, canPlay, "$(play)", `${isPaused ? "Resume" : "Play"} ${target}`);
    update(
      this.stopItem,
      canStop,
      isRecording ? "$(debug-stop) Recording" : "$(debug-stop)",
      `Stop ${isRecording ? "recording " : ""}${target}`,
    );
    this.stopItem.backgroundColor = isRecording
      ? new vscode.ThemeColor("statusBarItem.errorBackground")
      : undefined;
  }
}

/** The commands also work without the buttons */
function hasButtons() {
  return vscode.workspace.getConfiguration().get(TRANSPORT_SETTING) === true;
}

function createItem(id, name, command, priority) {
  const item = vscode.window.createStatusBarItem(
    `jsfx-plus.${id}`,
    // On the right of the one of `LiveStatus`
    vscode.StatusBarAlignment.Right,
    priority,
  );
  return Object.assign(item, { name, command });
}

function update(item, isVisible, text, tooltip) {
  item.text = text;
  item.tooltip = tooltip;
  item.accessibilityInformation = { label: tooltip, role: "button" };
  if (isVisible) {
    item.show();
  } else {
    item.hide();
  }
}

async function confirmStop({ project }) {
  const stop = "Stop Recording";
  const choice = await vscode.window.showWarningMessage(
    `REAPER is recording${project ? ` in “${project}”` : ""}. Stop it?`,
    { modal: true, detail: "REAPER may ask what to do with the recorded files." },
    stop,
  );
  return choice === stop;
}

/** Returns why nothing was done, if it failed */
function findFailure(live) {
  if (!live?.isConnected) {
    return describe(live).tooltip;
  }
  return live.isBusy ? "REAPER is busy, e.g. with a menu open" : live.error;
}

module.exports = { LiveTransport, TRANSPORT_SETTING };
