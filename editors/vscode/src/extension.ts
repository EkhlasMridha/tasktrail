// TaskTrail for VS Code (PLAN-29, 29.7 C).
//
// For each workspace folder it runs `tasktrail editor attach --path <folder>`. That program
// asks the TaskTrail daemon whose worktree the folder is: it exits 3 when it's no task's,
// else it prints a JSON line about the card (again whenever the card changes) and reads
// `focus` / `blur` lines from us. The status bar shows the card; a click opens it.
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

const attached = new Map<string, Attached>();
let item: vscode.StatusBarItem;

export function activate(context: vscode.ExtensionContext): void {
  item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  item.command = "tasktrail.openCard";
  context.subscriptions.push(item);

  context.subscriptions.push(
    vscode.commands.registerCommand("tasktrail.openCard", () => {
      const card = shownCard();
      if (!card) {
        vscode.window.showInformationMessage("This folder isn't a TaskTrail task's worktree.");
        return;
      }
      run(["open", card.link]);
    }),
  );

  for (const f of vscode.workspace.workspaceFolders ?? []) {
    attach(f);
  }
  context.subscriptions.push(
    vscode.workspace.onDidChangeWorkspaceFolders((e) => {
      e.removed.forEach((f) => detach(f.uri.fsPath));
      e.added.forEach((f) => attach(f));
    }),
    vscode.window.onDidChangeWindowState((s) => tellAll(s.focused ? "focus" : "blur")),
  );
}

export function deactivate(): void {
  for (const folder of [...attached.keys()]) {
    detach(folder);
  }
}

function program(): string {
  return vscode.workspace.getConfiguration("tasktrail").get<string>("path") || "tasktrail";
}

function run(args: string[]): void {
  const child = spawn(program(), args, { detached: true, stdio: "ignore", shell: process.platform === "win32" });
  child.on("error", (e) => vscode.window.showErrorMessage(`TaskTrail: couldn't run ${program()}: ${e.message}`));
  child.unref();
}

function attach(f: vscode.WorkspaceFolder): void {
  // Only folders on this computer: a remote window runs the extension there instead.
  if (f.uri.scheme !== "file" || attached.has(f.uri.fsPath)) {
    return;
  }
  const folder = f.uri.fsPath;
  const child = spawn(program(), ["editor", "attach", "--path", folder, "--editor", vscode.env.appName], {
    stdio: ["pipe", "pipe", "ignore"],
    shell: process.platform === "win32",
  });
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
  // No tasktrail on PATH, or not a task's worktree (exit 3): nothing to show.
  child.on("error", () => forget(folder, child));
  child.on("exit", () => forget(folder, child));
  if (vscode.window.state.focused) {
    child.stdin?.write("focus\n");
  }
}

function forget(folder: string, child: ChildProcess): void {
  if (attached.get(folder)?.child === child) {
    attached.delete(folder);
    show();
  }
}

function detach(folder: string): void {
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
