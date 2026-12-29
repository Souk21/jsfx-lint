const vscode = require("vscode");
const { countInstances, describe, findDocument, isEnabled, showError } = require("./live");

const VIEW = "jsfx-lint.instances";
const SELECT_COMMAND = "jsfx-lint.showInstance";
/** What each command resets, see `LiveStatus.recompileManually` */
const RECOMPILE_COMMANDS = {
  "jsfx-lint.recompile": "none",
  "jsfx-lint.recompileVariables": "variables",
  "jsfx-lint.recompileAll": "all",
};
/** Why the view is empty, or `"running"`. `viewsWelcome` in `package.json` has a text for each one. */
const STATE_KEY = "jsfx-lint.instancesState";
const DELAY = 1000;

/**
 * Tree of the instances of the last active JSFX file, to choose or recompile them, with their compilation errors. This is the only view
 * that explains why there are no live values.
 */
class LiveInstances {
  /** @type {vscode.TextDocument | undefined} */
  document;
  /** `{ kind, id, instance, target, item }`, where `kind` is `"all"`, `"instance"` or `"error"`. The first two can have `children`. */
  nodes = [];
  /** What is shown, to only update the view if needed */
  shown;
  state;
  timer;
  /** Only the response to the last request is shown */
  lastRequest = 0;
  changed = new vscode.EventEmitter();
  onDidChangeTreeData = this.changed.event;

  constructor(liveStatus) {
    this.liveStatus = liveStatus;
    this.view = vscode.window.createTreeView(VIEW, { treeDataProvider: this });
    const run = (action) => async (node) => {
      try {
        await action(node);
      } catch (error) {
        showError(error);
      }
      this.refresh();
    };
    this.disposables = [
      this.view,
      this.changed,
      this.view.onDidChangeVisibility(() => this.refresh()),
      vscode.window.onDidChangeActiveTextEditor(() => this.refresh()),
      vscode.commands.registerCommand(
        SELECT_COMMAND,
        run(({ document, instance }) => liveStatus.select(document, instance)),
      ),
      ...Object.entries(RECOMPILE_COMMANDS).map(([command, reset]) =>
        vscode.commands.registerCommand(
          command,
          run((node) => this.recompile(reset, node)),
        ),
      ),
      vscode.commands.registerCommand(
        "jsfx-lint.goToLiveError",
        run((location) => liveStatus.goToError(location)),
      ),
    ];
  }

  dispose() {
    this.lastRequest++;
    clearTimeout(this.timer);
    vscode.Disposable.from(...this.disposables).dispose();
  }

  getChildren(node) {
    return node ? node.children : this.nodes;
  }

  getTreeItem({ item }) {
    return item;
  }

  findDocument() {
    this.document = findDocument(this.document) ?? this.document;
    return this.document;
  }

  /** Updates the view, then does it again regularly while it's visible */
  async refresh() {
    const request = ++this.lastRequest;
    clearTimeout(this.timer);
    const document = this.findDocument();
    if (!this.view.visible) {
      return;
    }
    const live = document && (await this.liveStatus.list(document, true));
    if (request === this.lastRequest) {
      this.show(document, live);
      this.timer = setTimeout(() => this.refresh(), DELAY);
    }
  }

  show(document, live) {
    const name = document?.uri.path.split("/").pop();
    this.view.description = document?.isDirty ? `${name} (unsaved)` : name;
    const instances = live?.instances ?? [];
    const state = !document
      ? "noFile"
      : !live
        ? "noServer"
        : !live.isConnected
          ? "disconnected"
          : instances.length
            ? "running"
            : "unused";
    if (state !== this.state) {
      this.state = state;
      vscode.commands.executeCommand("setContext", STATE_KEY, state);
    }
    const shown = JSON.stringify([document?.uri.toString(), instances]);
    if (shown !== this.shown) {
      this.shown = shown;
      this.nodes = createNodes(document, instances);
      this.changed.fire();
    }
  }

  /** `node` is `undefined` if the command is not run from an instance: uses the selected one, or else all of them */
  async recompile(reset, node) {
    if (!isEnabled()) {
      vscode.window.showInformationMessage("Turn on live values first.");
      return;
    }
    if (node?.target) {
      await this.liveStatus.recompileManually(node.document, reset, node.instance, node.target);
      return;
    }
    const document = this.findDocument();
    if (!document) {
      vscode.window.showInformationMessage("Open a JSFX file first.");
      return;
    }
    const live = await this.liveStatus.list(document, false);
    if (!live?.instances.length) {
      vscode.window.showWarningMessage(`JSFX+: ${describe(live).tooltip}`);
      return;
    }
    const selected = live.instances.find(({ isSelected }) => isSelected);
    const target = selected?.label ?? countInstances(live.instances.length);
    await this.liveStatus.recompileManually(document, reset, selected?.instance ?? null, target);
  }
}

function createNodes(document, instances) {
  const isAll = !instances.some(({ isSelected }) => isSelected);
  const nodes = instances.map((live) => {
    const { instance, label, project, lastError } = live;
    // There is no choice with only one
    const isShown = live.isSelected || instances.length === 1;
    const node = createNode(document, "instance", instance, label, isShown);
    node.item.description = project ?? "";
    if (lastError) {
      node.item.collapsibleState = vscode.TreeItemCollapsibleState.Expanded;
      // VS Code would remember that it had no children
      node.item.id += ":failed";
      node.children = [createError(node.item.id, live)];
    }
    return node;
  });
  if (instances.length > 1) {
    const all = createNode(document, "all", null, "All Instances", isAll);
    all.target = countInstances(instances.length);
    nodes.unshift(all);
  }
  return nodes;
}

/** Instance, or all of them if `instance` is `null` */
function createNode(document, kind, instance, label, isShown) {
  const item = new vscode.TreeItem(label);
  const node = { kind, document, instance, target: label, item, children: [] };
  item.id = JSON.stringify([document.uri.toString(), instance]);
  item.contextValue = kind;
  // Labels stay aligned
  item.iconPath = new vscode.ThemeIcon(isShown ? "check" : "blank");
  item.accessibilityInformation = { label: isShown ? `${label}, shown` : label };
  item.command = { command: SELECT_COMMAND, title: "Show", arguments: [node] };
  return node;
}

function createError(parent, { lastError, errorLocation }) {
  const item = new vscode.TreeItem(lastError);
  item.id = `${parent}:error`;
  item.tooltip = lastError;
  item.iconPath = new vscode.ThemeIcon("error", new vscode.ThemeColor("list.errorForeground"));
  if (errorLocation) {
    item.command = {
      command: "jsfx-lint.goToLiveError",
      title: "Go to Error",
      arguments: [errorLocation],
    };
  }
  return { kind: "error", item, children: [] };
}

module.exports = { LiveInstances };
