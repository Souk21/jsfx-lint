const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vscode = require("vscode");
const { DocumentColorRequest, LanguageClient } = require("vscode-languageclient/node");
const { LIVE_VALUES_SETTING, LiveStatus } = require("./live");
const { LiveTransport, TRANSPORT_SETTING } = require("./live_transport");
const { LiveViews } = require("./live_views");

const PATH_SETTING = "jsfx-plus.path";
const LINTS_SETTING = "jsfx-plus.lints";
/** Groups of settings */
const INLAY_HINTS_SETTING = "jsfx-plus.inlayHints";
const CODE_LENS_SETTING = "jsfx-plus.codeLens";
/** Start of a section. Unlike `desc:`, it's unlikely in other kinds of files, and also in the ones to import. */
const SECTION = /^@(init|slider|block|sample|serialize|gfx)\b/m;
/** Scheme of the read-only documents that show the output of the preprocessor */
const EXPANSION_SCHEME = "jsfx-plus-expansion";

class Client extends LanguageClient {
  isStarting = true;

  error(message, data, showNotification) {
    // `start` shows its own message, so this only goes to the output channel
    super.error(message, data, this.isStarting ? false : showNotification);
  }
}

/** @type {Client | undefined} */
let client;
/** The server is only started when a JSFX file is opened, as the extension is also activated by plain text files */
let isStartRequested = false;
/** Binary included in the extension, if this package has one */
let bundledBinary;
/** @type {LiveStatus | undefined} */
let liveStatus;
/** @type {LiveTransport | undefined} */
let liveTransport;
/** URIs of the open documents whose language was detected, to let users change it back */
const detected = new Set();
/** Starts and stops are queued, so that two servers never run at the same time */
let queue = Promise.resolve();
/** Text of the expansions, by URI. Kept until they are closed. */
const expansions = new Map();
const expansionChanged = new vscode.EventEmitter();
/** Colors that can't be edited, by URI of their document: `{ version, decorations }` */
const computedColors = new Map();
/** Same square as the one VS Code draws for the colors that can be edited */
const colorSquare = vscode.window.createTextEditorDecorationType({
  rangeBehavior: vscode.DecorationRangeBehavior.ClosedClosed,
  before: {
    contentText: " ",
    border: "solid 0.1em #000",
    margin: "0.1em 0.2em 0 0.2em",
    width: "0.8em",
    height: "0.8em",
  },
  dark: { before: { border: "solid 0.1em #eee" } },
});

exports.activate = (context) => {
  bundledBinary = context.asAbsolutePath(
    path.join("bin", process.platform === "win32" ? "jsfx-lint.exe" : "jsfx-lint"),
  );
  liveStatus = new LiveStatus(
    () => client,
    () => queue,
    restart,
  );
  const liveViews = new LiveViews(
    context.extensionUri,
    () => client,
    () => queue,
    liveStatus,
  );
  liveTransport = new LiveTransport(
    () => client,
    () => queue,
    liveViews,
  );
  context.subscriptions.push(
    liveStatus,
    liveViews,
    liveTransport,
    liveStatus.onDidSelect(() => {
      liveViews.refresh();
      // It may be in another project
      liveTransport.refresh();
    }),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration(PATH_SETTING) && isStartRequested) {
        restart();
      }
      if (
        event.affectsConfiguration(LINTS_SETTING) ||
        event.affectsConfiguration(INLAY_HINTS_SETTING) ||
        event.affectsConfiguration(CODE_LENS_SETTING) ||
        event.affectsConfiguration(LIVE_VALUES_SETTING)
      ) {
        enqueue(sendSettings);
      }
      if (event.affectsConfiguration(LIVE_VALUES_SETTING)) {
        liveStatus.refresh();
      }
      if (
        event.affectsConfiguration(LIVE_VALUES_SETTING) ||
        event.affectsConfiguration(TRANSPORT_SETTING)
      ) {
        liveTransport.refresh();
      }
      if (event.affectsConfiguration("editor.colorDecorators")) {
        showComputedColors();
      }
    }),
    colorSquare,
    vscode.window.onDidChangeVisibleTextEditors(showComputedColors),
    expansionChanged,
    vscode.workspace.registerTextDocumentContentProvider(EXPANSION_SCHEME, {
      onDidChange: expansionChanged.event,
      provideTextDocumentContent: (uri) => expansions.get(uri.toString()),
    }),
    vscode.workspace.onDidOpenTextDocument(onOpen),
    vscode.workspace.onDidCloseTextDocument((document) => {
      // Changing the language of a document also closes it, then opens it again
      if (document.isClosed) {
        expansions.delete(document.uri.toString());
        detected.delete(document.uri.toString());
      }
      computedColors.delete(document.uri.toString());
    }),
    vscode.commands.registerCommand("jsfx-plus.expandBlock", () => expand(true)),
    vscode.commands.registerCommand("jsfx-plus.expandFile", () => expand(false)),
    vscode.commands.registerCommand("jsfx-plus.restart", restart),
    // Not in the command palette, as it's only for the lenses of the server
    vscode.commands.registerCommand("jsfx-lint.showReferences", showReferences),
    vscode.commands.registerCommand("jsfx-lint.rename", startRename),
  );
  vscode.workspace.textDocuments.forEach(onOpen);
  liveStatus.refresh();
  liveTransport.refresh();
  return queue;
};

exports.deactivate = () => enqueue(stop);

/** Also called when the language of a document changes */
function onOpen(document) {
  if (document.languageId === "jsfx") {
    if (!isStartRequested && ["file", "untitled"].includes(document.uri.scheme)) {
      isStartRequested = true;
      enqueue(start);
    }
  } else {
    detectLanguage(document);
  }
}

/** Finds the effects without a known extension that don't start with `desc:`, as VS Code only looks at the first line */
async function detectLanguage(document) {
  const key = document.uri.toString();
  if (
    document.languageId !== "plaintext" ||
    document.uri.scheme !== "file" ||
    /\.(txt|log)$/i.test(document.uri.path) ||
    detected.has(key) ||
    !SECTION.test(document.getText())
  ) {
    return;
  }
  detected.add(key);
  try {
    await vscode.languages.setTextDocumentLanguage(document, "jsfx");
  } catch (error) {
    // It may have been closed already
    console.error("jsfx-plus: could not set the language", error);
  }
}

function enqueue(task) {
  queue = queue.then(task);
  return queue;
}

function restart() {
  isStartRequested = true;
  return enqueue(async () => {
    await stop();
    await start();
  });
}

async function start() {
  const command = binaryPath();
  const newClient = new Client(
    "jsfx-plus",
    "JSFX+",
    { command, args: ["--lsp"] },
    {
      // Only these schemes, to ignore read-only documents such as the old side of a git diff
      documentSelector: [
        { scheme: "file", language: "jsfx" },
        { scheme: "untitled", language: "jsfx" },
      ],
      // The protocol can't refresh colors, so this asks the server for its own notification. It also has no command to show
      // references, or to rename.
      initializationOptions: {
        colorsChanged: true,
        showReferences: true,
        startRename: true,
        ...settings(),
      },
      // Don't retry, and don't show a message as `start` does
      initializationFailedHandler: () => false,
      middleware: {
        provideDocumentColors: (document, token) =>
          provideColors(newClient, document, token),
        provideCompletionItem: completeWithParameterHints,
      },
    },
  );
  newClient.onNotification("jsfx-lint/colorsChanged", ({ uri }) =>
    updateComputedColors(newClient, uri),
  );
  try {
    await newClient.start();
    newClient.isStarting = false;
    client = newClient;
  } catch (error) {
    // Not awaited, as `activate` would wait for the user to close the message
    showStartError(command, error);
  }
}

/**
 * Shows the parameters of a function when it's accepted from the suggestions. VS Code only does it when the parenthesis is
 * typed, not when it's inserted.
 */
async function completeWithParameterHints(document, position, context, token, next) {
  const result = await next(document, position, context, token);
  const items = Array.isArray(result) ? result : (result?.items ?? []);
  for (const item of items) {
    // The server puts the cursor between the parentheses if there are parameters
    if (
      item.kind === vscode.CompletionItemKind.Function &&
      item.insertText instanceof vscode.SnippetString &&
      item.insertText.value.endsWith("($1)$0")
    ) {
      item.command = {
        command: "editor.action.triggerParameterHints",
        title: "Show the parameters",
      };
    }
  }
  return result;
}

/** Opens the list of references of a function, when the text above it is clicked */
function showReferences(uri, position, locations) {
  const converter = client?.protocol2CodeConverter;
  if (!converter) {
    return;
  }
  return vscode.commands.executeCommand(
    "editor.action.showReferences",
    converter.asUri(uri),
    converter.asPosition(position),
    locations.map(converter.asLocation),
  );
}

/** Moves the cursor to a variable that was just extracted, and lets the user choose its name */
function startRename(uri, position) {
  const converter = client?.protocol2CodeConverter;
  if (!converter) {
    return;
  }
  return vscode.commands.executeCommand("editor.action.rename", [
    converter.asUri(uri),
    converter.asPosition(position),
  ]);
}

async function stop() {
  const oldClient = client;
  client = undefined;
  computedColors.clear();
  showComputedColors();
  try {
    await oldClient?.dispose();
  } catch (error) {
    // The server may have crashed already
    console.error("jsfx-plus: could not stop the server", error);
  }
}

/**
 * Returns the colors that can be edited, and draws the other ones. VS Code opens its color picker for all the colors that it
 * gets, even if they can't be edited.
 */
async function provideColors(client, document, token) {
  const { version } = document;
  const params = {
    textDocument: client.code2ProtocolConverter.asTextDocumentIdentifier(document),
  };
  let colors;
  try {
    // Not using the default implementation, as it drops `isEditable`
    colors = await client.sendRequest(DocumentColorRequest.method, params, token);
  } catch (error) {
    return client.handleFailedRequest(DocumentColorRequest.type, token, error, null);
  }
  if (token.isCancellationRequested) {
    return null;
  }
  // Otherwise, there is a more recent request, or there will be one
  if (document.version === version && !document.isClosed) {
    const decorations = colors
      .filter((color) => !color.isEditable)
      .map(({ range, color }) => ({
        range: client.protocol2CodeConverter.asRange(range),
        renderOptions: { before: { backgroundColor: toCss(color) } },
      }));
    computedColors.set(document.uri.toString(), { version, decorations });
    showComputedColors();
  }
  return client.protocol2CodeConverter.asColorInformations(
    colors.filter((color) => color.isEditable),
  );
}

/**
 * Draws the computed colors of a document again, after a change in another one. The colors that VS Code draws only depend on
 * the text of their document, so they are still right.
 */
async function updateComputedColors(client, uri) {
  const key = client.protocol2CodeConverter.asUri(uri).toString();
  const document = vscode.workspace.textDocuments.find(
    (document) => document.uri.toString() === key,
  );
  if (!document) {
    return;
  }
  const source = new vscode.CancellationTokenSource();
  try {
    await provideColors(client, document, source.token);
  } catch (error) {
    console.error("jsfx-plus: could not update the colors", error);
  } finally {
    source.dispose();
  }
}

function toCss({ red, green, blue, alpha }) {
  const [r, g, b] = [red, green, blue].map((value) => Math.round(value * 255));
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

function showComputedColors() {
  for (const editor of vscode.window.visibleTextEditors) {
    const { document } = editor;
    const colors = computedColors.get(document.uri.toString());
    const isEnabled = vscode.workspace
      .getConfiguration("editor", document)
      .get("colorDecorators");
    if (!colors || !isEnabled) {
      editor.setDecorations(colorSquare, []);
    } else if (colors.version === document.version) {
      editor.setDecorations(colorSquare, colors.decorations);
    }
    // Otherwise, VS Code moves the squares with the text until the new colors are known
  }
}

/** Shows the output of the `<? ?>` block at the cursor, or the entire preprocessed file, next to the editor */
async function expand(onlyBlock) {
  const editor = vscode.window.activeTextEditor;
  if (
    editor?.document.languageId !== "jsfx" ||
    !["file", "untitled"].includes(editor.document.uri.scheme)
  ) {
    vscode.window.showInformationMessage("Open a JSFX file first.");
    return;
  }
  // The server may still be starting
  await queue;
  if (!client) {
    vscode.window.showErrorMessage("JSFX+: the language server is not running.");
    return;
  }
  const { document } = editor;
  const position = editor.selection.active;
  const uri = client.code2ProtocolConverter.asUri(document.uri);
  let text;
  try {
    // Can take seconds, if there is an endless loop
    text = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Window, title: "Expanding JSFX" },
      () =>
        onlyBlock
          ? client.sendRequest("jsfx-lint/expandBlock", {
              textDocument: { uri },
              position: client.code2ProtocolConverter.asPosition(position),
            })
          : client.sendRequest("jsfx-lint/expandFile", { uri }),
    );
  } catch (error) {
    vscode.window.showErrorMessage(`JSFX+: could not expand: ${error?.message ?? error}`);
    return;
  }
  if (!text) {
    const reason =
      text === ""
        ? "The output of the preprocessor is empty."
        : `There is no <? ?> block ${onlyBlock ? "at the cursor" : "in this file"}.`;
    vscode.window.showInformationMessage(reason);
    return;
  }
  await showExpansion(document, onlyBlock, text);
}

async function showExpansion(source, onlyBlock, text) {
  const name = path.posix.basename(source.uri.path).replace(/\.jsfx(-inc)?$/i, "");
  // The same one is used for all the blocks of a file, to not fill the editor with tabs
  const details = onlyBlock ? "expanded block" : "expanded";
  const uri = vscode.Uri.from({
    scheme: EXPANSION_SCHEME,
    path: `/${name} (${details}).jsfx`,
    // Files in different directories can have the same name
    query: source.uri.toString(),
  });
  expansions.set(uri.toString(), text);
  // Updates it if it's already open
  expansionChanged.fire(uri);
  const document = await vscode.workspace.openTextDocument(uri);
  await vscode.window.showTextDocument(document, {
    viewColumn: vscode.ViewColumn.Beside,
    preserveFocus: true,
    preview: false,
  });
}

/** Settings that the server uses */
function settings() {
  const configuration = vscode.workspace.getConfiguration();
  return {
    // Only the severities that are not the default ones
    lints: configuration.get(LINTS_SETTING),
    inlayHints: configuration.get(INLAY_HINTS_SETTING),
    codeLens: configuration.get(CODE_LENS_SETTING),
    liveValues: configuration.get(LIVE_VALUES_SETTING),
  };
}

async function sendSettings() {
  try {
    await client?.sendNotification("workspace/didChangeConfiguration", {
      settings: { "jsfx-lint": settings() },
    });
  } catch (error) {
    // The server may have crashed
    console.error("jsfx-plus: could not send the settings", error);
  }
}

function binaryPath() {
  const setting = vscode.workspace.getConfiguration().get(PATH_SETTING)?.trim();
  if (!setting) {
    return fs.existsSync(bundledBinary) ? bundledBinary : "jsfx-lint";
  }
  return setting.startsWith("~/")
    ? path.join(os.homedir(), setting.slice(2))
    : setting;
}

async function showStartError(command, error) {
  const openSettings = "Open Settings";
  const choice = await vscode.window.showErrorMessage(
    `JSFX+: could not start jsfx-lint ("${command}"): ${error?.message ?? error}. Check the "${PATH_SETTING}" setting.`,
    openSettings,
  );
  if (choice === openSettings) {
    vscode.commands.executeCommand("workbench.action.openSettings", PATH_SETTING);
  }
}
