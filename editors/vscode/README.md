# TaskTrail for VS Code

When the folder you open is a TaskTrail task's worktree, the status bar shows the task
(`⎇ TT-12 · Work in Progress`) and a click opens its card in TaskTrail, in a terminal tab. TaskTrail's card
shows that the worktree is open, and counts the time this window had focus.

It runs `tasktrail editor attach` for each workspace folder; folders that aren't a task's
worktree are left alone. If TaskTrail stops or restarts, the window links up again within
seconds of it running. When the task doesn't show, look at **Output → TaskTrail**. It works in VS Code, Cursor and VSCodium.

Install it with `tasktrail editor install` (the installer does this when Node is present).
To build it by hand: `npm ci && npx @vscode/vsce package`.

Setting: `tasktrail.path`, the tasktrail program, when it isn't on PATH.
