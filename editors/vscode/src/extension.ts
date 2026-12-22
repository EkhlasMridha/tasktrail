// TaskTrail for VS Code (PLAN-29, 29.7 C).
//
// For each workspace folder it runs `tasktrail editor attach --path <folder>`. That program
// asks the TaskTrail daemon whose worktree the folder is: it exits 3 when it's no task's,
// else it prints a JSON line about the card (again whenever the card changes) and reads
// `focus` / `blur` lines from us. The status bar shows the card; a click opens it in a
// terminal tab. When the daemon goes away (an update, a restart) it attaches again later.
// Problems are written to the "TaskTrail" output channel.
import * as vscode from "vscode";
import { spawn, ChildProcess } from "child_process";

interface CardLine {
  card: string;
  code: string;
  title: string;
  board: string;
  label: string;
  link: string;
}

interface Attached {
  folder: string;
  child: ChildProcess;
  card?: CardLine;
}

/// `attach` exits with these when trying again can't help.
const NOT_A_WORKTREE = 3;
const BAD_ARGUMENTS = 2;
const RETRY_MS = 10_000;

const attached = new Map<string, Attached>();
/// Folders whose link was lost, and the timer that attaches them again.
const retries = new Map<string, NodeJS.Timeout>();
/// The terminal each card is open in, by the card's link.
const terminals = new Map<string, vscode.Terminal>();
let item: vscode.StatusBarItem;
let log: vscode.OutputChannel;

export function activate(context: vscode.ExtensionContext): void {
  item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  item.command = "tasktrail.openCard";
  log = vscode.window.createOutputChannel("TaskTrail");
  context.subscriptions.push(item, log);

  context.subscriptions.push(
    vscode.commands.registerCommand("tasktrail.openCard", () => {
      const card = shownCard();
      if (!card) {
        vscode.window.showInformationMessage("This folder isn't a TaskTrail task's worktree.");
        return;
      }
      openCard(card);
    }),
  );

  for (const f of vscode.workspace.workspaceFolders ?? []) {
    attach(f, true);
  }
  context.subscriptions.push(
    vscode.workspace.onDidChangeWorkspaceFolders((e) => {
      e.removed.forEach((f) => detach(f.uri.fsPath));
      e.added.forEach((f) => attach(f, true));
    }),
    vscode.window.onDidChangeWindowState((s) => tellAll(s.focused ? "focus" : "blur")),
    vscode.window.onDidChangeActiveTextEditor(() => show()),
    vscode.window.onDidCloseTerminal((t) => {
      for (const [link, open] of terminals) {
        if (open === t) {
          terminals.delete(link);
        }
      }
    }),
  );
}

export function deactivate(): void {
  for (const folder of [...attached.keys(), ...retries.keys()]) {
    detach(folder);
  }
}

function program(): string {
  return vscode.workspace.getConfiguration("tasktrail").get<string>("path") || "tasktrail";
}

/// The board is a full-screen terminal program: it needs a terminal to show in.
function openCard(card: CardLine): void {
  let terminal = terminals.get(card.link);
  if (!terminal || terminal.exitStatus) {
    terminal = vscode.window.createTerminal({
      name: `TaskTrail ${card.code}`,
      shellPath: program(),
      shellArgs: ["open", card.link],
      location: vscode.TerminalLocation.Editor,
    });
    terminals.set(card.link, terminal);
  }
  terminal.show();
}

/// `start`: start the TaskTrail daemon when it isn't running. Not when attaching again: the
/// user or the installer may have stopped it on purpose.
function attach(f: vscode.WorkspaceFolder, start: boolean): void {
  // Only folders on this computer: a remote window runs the extension there instead.
  if (f.uri.scheme !== "file" || attached.has(f.uri.fsPath)) {
    return;
  }
  const folder = f.uri.fsPath;
  const args = ["editor", "attach", "--path", folder, "--editor", vscode.env.appName];
  if (!start) {
    args.push("--no-start");
  }
  // No shell: it would split "Visual Studio Code" and folders with spaces into words.
  const child = spawn(program(), args, { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
  const a: Attached = { folder, child };
  attached.set(folder, a);
  let buffer = "";
  child.stdout?.on("data", (chunk: Buffer) => {
    buffer += chunk.toString("utf8");
    let nl: number;
    while ((nl = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, nl).trim();
      buffer = buffer.slice(nl + 1);
      if (line) {
        try {
          a.card = JSON.parse(line) as CardLine;
        } catch {
          continue;
        }
        show();
      }
    }
  });
  let problem = "";
  child.stderr?.on("data", (chunk: Buffer) => {
    problem = (problem + chunk.toString("utf8")).slice(-2000);
  });
  // The program may end while a line is on its way to it: "close" below handles that.
  child.stdin?.on("error", () => undefined);
  child.on("error", (e) => {
    log.appendLine(`Couldn't run ${program()}: ${e.message}. The setting tasktrail.path says where it is.`);
    forget(folder, child);
  });
  child.on("close", (code) => {
    if (!forget(folder, child) || code === NOT_A_WORKTREE) {
      return;
    }
    // While the daemon stays stopped, only the first failure is written.
    if (start || a.card) {
      log.appendLine(`${folder}: the link to TaskTrail ended (exit ${code}). ${problem.trim()}`);
    }
    if (code !== BAD_ARGUMENTS) {
      retries.set(
        folder,
        setTimeout(() => {
          retries.delete(folder);
          attach(f, false);
        }, RETRY_MS),
      );
    }
  });
  if (vscode.window.state.focused) {
    child.stdin?.write("focus\n");
  }
}

/// False when the folder was let go already (closed, or its program never started).
function forget(folder: string, child: ChildProcess): boolean {
  if (attached.get(folder)?.child !== child) {
    return false;
  }
  attached.delete(folder);
  show();
  return true;
}

function detach(folder: string): void {
  clearTimeout(retries.get(folder));
  retries.delete(folder);
  const a = attached.get(folder);
  if (!a) {
    return;
  }
  attached.delete(folder);
  // Closing stdin tells TaskTrail the window is gone; it then exits by itself.
  a.child.stdin?.end();
  setTimeout(() => a.child.kill(), 2000).unref();
  show();
}

function tellAll(line: string): void {
  for (const a of attached.values()) {
    a.child.stdin?.write(line + "\n");
  }
}

function shownCard(): CardLine | undefined {
  const active = vscode.window.activeTextEditor?.document.uri;
  const folder = active ? vscode.workspace.getWorkspaceFolder(active)?.uri.fsPath : undefined;
  const here = folder ? attached.get(folder)?.card : undefined;
  return here ?? [...attached.values()].find((a) => a.card)?.card;
}

function show(): void {
  const card = shownCard();
  if (!card) {
    item.hide();
    return;
  }
  item.text = `$(git-branch) ${card.label}`;
  item.tooltip = `${card.code} ${card.title}\nClick to open the card in TaskTrail`;
  item.show();
}
