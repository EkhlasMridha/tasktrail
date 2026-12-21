//! Shared dependencies work as usual (PLAN-31, 31.5 phase 2): a small project with
//! TypeScript, ESLint (flat config, typescript-eslint's typed rules, eslint-plugin-import),
//! a Next.js app and Node's test runner, installed normally in worktree A and shared from
//! the store into worktree B. `tsc --noEmit`, `eslint .`, `next build` and the tests give
//! the same results in both.
//!
//! Needs npm and the network (it installs real packages), so it is ignored by default:
//! `cargo test -p tasktrail-setup --test deps_tools -- --ignored`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tasktrail_core::proc::{self, git};
use tasktrail_core::settings::{GlobalDeps, ProjectSettings};
use tasktrail_setup::deps::{self, Ctx, Done, Options};

const PACKAGE: &str = r#"{
  "name": "fixture",
  "private": true,
  "scripts": { "build": "next build", "lint": "eslint .", "test": "node --test" },
  "dependencies": { "next": "15.5.4", "react": "19.1.1", "react-dom": "19.1.1" },
  "devDependencies": {
    "typescript": "5.9.2",
    "@types/node": "22.18.6",
    "@types/react": "19.1.13",
    "@types/react-dom": "19.1.9",
    "eslint": "9.36.0",
    "typescript-eslint": "8.44.1",
    "eslint-plugin-import": "2.32.0"
  }
}"#;

const ESLINT: &str = r#"import tseslint from "typescript-eslint";
import importPlugin from "eslint-plugin-import";
export default tseslint.config(
  { ignores: [".next/**", "next-env.d.ts", "eslint.config.mjs", "next.config.mjs", "test/**"] },
  ...tseslint.configs.recommendedTypeChecked,
  {
    languageOptions: { parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname } },
    plugins: { import: importPlugin },
    rules: { "import/no-extraneous-dependencies": "error", "@typescript-eslint/no-floating-promises": "error" },
  },
);
"#;

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "ES2022", "lib": ["dom", "dom.iterable", "es2022"], "strict": true, "noEmit": true, "module": "esnext",
    "moduleResolution": "bundler", "jsx": "preserve", "esModuleInterop": true, "skipLibCheck": true,
    "isolatedModules": true, "incremental": true, "resolveJsonModule": true, "allowJs": false,
    "plugins": [{ "name": "next" }]
  },
  "include": ["next-env.d.ts", "**/*.ts", "**/*.tsx"],
  "exclude": ["node_modules"]
}"#;

const PAGE: &str = r#"import { greet } from "../lib/greet";
export default function Home() {
  return <main>{greet("TaskTrail")}</main>;
}
"#;

const LAYOUT: &str = r#"import type { ReactNode } from "react";
export default function RootLayout({ children }: { children: ReactNode }) {
  return (<html lang="en"><body>{children}</body></html>);
}
"#;

const GREET: &str = r#"export function greet(name: string): string {
  return `Hello, ${name}`;
}
"#;

const TEST: &str = r#"const test = require("node:test");
const assert = require("node:assert");
test("react resolves once, from the worktree", () => {
  const p = require.resolve("react");
  assert.ok(p.startsWith(process.cwd()), p);
});
"#;

fn run(dir: &Path, line: &str) -> (bool, String) {
    let mut cmd = proc::shell(line);
    cmd.current_dir(dir);
    match proc::run_code(cmd, Duration::from_secs(900)) {
        Ok((code, out)) => (code == Some(0), out),
        Err(e) => (false, format!("{e:#}")),
    }
}

/// The output with the worktree's own path and timings taken out, to compare.
fn plain(out: &str, tree: &Path) -> String {
    let t = tree.display().to_string();
    out.lines()
        .map(|l| l.replace(&t, "<tree>"))
        .filter(|l| !l.contains(" ms") && !l.contains("duration_ms") && !l.contains("Compiled") && !l.contains("Collecting") && !l.contains("Generating") && !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
#[ignore = "needs npm and the network"]
fn tools_work_the_same_in_a_shared_worktree() {
    let root = std::env::temp_dir().join(format!("tt-deps-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let primary = root.join("app");
    for d in ["app", "lib", "test"] {
        std::fs::create_dir_all(primary.join(d)).unwrap();
    }
    let files: [(&str, &str); 9] = [
        ("package.json", PACKAGE),
        ("eslint.config.mjs", ESLINT),
        ("tsconfig.json", TSCONFIG),
        ("next.config.mjs", "export default {};\n"),
        ("next-env.d.ts", "/// <reference types=\"next\" />\n/// <reference types=\"next/image-types/global\" />\n"),
        ("app/page.tsx", PAGE),
        ("app/layout.tsx", LAYOUT),
        ("lib/greet.ts", GREET),
        ("test/resolve.test.js", TEST),
    ];
    for (f, text) in files {
        std::fs::write(primary.join(f), text).unwrap();
    }
    std::fs::write(primary.join(".gitignore"), "node_modules\n.next\n*.tsbuildinfo\n.eslintcache\n").unwrap();
    git(&primary, &["init", "-q", "-b", "main"]).unwrap();
    git(&primary, &["config", "user.email", "t@example.com"]).unwrap();
    git(&primary, &["config", "user.name", "t"]).unwrap();
    let (ok, out) = run(&primary, "npm install --package-lock-only --no-audit --no-fund");
    assert!(ok, "{out}");
    git(&primary, &["add", "."]).unwrap();
    git(&primary, &["commit", "-qm", "fixture"]).unwrap();

    let mut settings = ProjectSettings::default();
    settings.deps.shared = true;
    let ctx = Ctx { repo_id: "fixture".into(), name: "fixture".into(), primary: primary.clone(), settings, global: GlobalDeps::default(), data_dir: root.join("data"), holder: "TK-1".into(), branch: None };
    let tree = |b: &str| -> PathBuf {
        let t = root.join(format!("app.{b}"));
        git(&primary, &["worktree", "add", "-q", "-b", b, &t.display().to_string()]).unwrap();
        t
    };
    let a = tree("a");
    let r = deps::ensure(&ctx, &a, Options::default(), &mut |l| eprintln!("A: {l}")).unwrap();
    assert!(matches!(r[0].done, Done::Installed { stored: true, .. }), "{r:?}");
    let b = tree("b");
    let r = deps::ensure(&ctx, &b, Options::default(), &mut |l| eprintln!("B: {l}")).unwrap();
    assert!(matches!(r[0].done, Done::Shared { .. }), "{r:?}");

    for line in ["npx tsc --noEmit", "npx eslint .", "npx next build", "node --test"] {
        let (ok_a, out_a) = run(&a, line);
        let (ok_b, out_b) = run(&b, line);
        eprintln!("{line}: A {ok_a}, B {ok_b}");
        assert!(ok_a, "{line} in A:\n{out_a}");
        assert!(ok_b, "{line} in B (shared):\n{out_b}");
        if !line.contains("next build") {
            assert_eq!(plain(&out_a, &a), plain(&out_b, &b), "{line} gives the same output");
        }
    }
    // A lint error shows the same in both (the typed rules really run).
    for t in [&a, &b] {
        std::fs::write(t.join("lib/bad.ts"), "export async function f() { return 1; }\nexport function g() { f(); }\n").unwrap();
        let (ok, out) = run(t, "npx eslint lib/bad.ts");
        assert!(!ok && out.contains("no-floating-promises"), "{out}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Writes a Yarn classic project with these dependencies in `dir` and makes its lockfile.
fn yarn_project(dir: &Path, deps: &str) -> (String, String) {
    std::fs::create_dir_all(dir).unwrap();
    let pkg = format!(r#"{{"name":"fixture","version":"1.0.0","private":true,"dependencies":{{{deps}}}}}"#);
    std::fs::write(dir.join("package.json"), &pkg).unwrap();
    let (ok, out) = run(dir, "yarn install --ignore-scripts --non-interactive");
    assert!(ok, "{out}");
    (pkg, std::fs::read_to_string(dir.join("yarn.lock")).unwrap())
}

#[test]
#[ignore = "needs Yarn classic and the network"]
fn yarn_installs_only_the_packages_the_store_has_not_got() {
    let root = std::env::temp_dir().join(format!("tt-deps-yarn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let first = r#""typescript":"5.9.2","chalk":"4.1.2","debug":"4.3.4","ms":"2.0.0","semver":"7.6.0","esbuild":"0.25.10""#;
    let second = r#""typescript":"5.9.2","chalk":"4.1.2","debug":"4.3.4","ms":"2.0.0","semver":"7.6.3","esbuild":"0.25.10","is-number":"7.0.0""#;
    let (pkg1, lock1) = yarn_project(&root.join("gen1"), first);
    let (pkg2, lock2) = yarn_project(&root.join("gen2"), second);

    let primary = root.join("app");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::write(primary.join("package.json"), &pkg1).unwrap();
    std::fs::write(primary.join("yarn.lock"), &lock1).unwrap();
    std::fs::write(primary.join(".gitignore"), "node_modules\n").unwrap();
    git(&primary, &["init", "-q", "-b", "main"]).unwrap();
    git(&primary, &["config", "user.email", "t@example.com"]).unwrap();
    git(&primary, &["config", "user.name", "t"]).unwrap();
    git(&primary, &["add", "."]).unwrap();
    git(&primary, &["commit", "-qm", "fixture"]).unwrap();
    let mut settings = ProjectSettings::default();
    settings.deps.shared = true;
    let ctx = Ctx { repo_id: "fixture".into(), name: "fixture".into(), primary: primary.clone(), settings, global: GlobalDeps::default(), data_dir: root.join("data"), holder: "TK-1".into(), branch: None };
    let tree = |b: &str| -> PathBuf {
        let t = root.join(format!("app.{b}"));
        git(&primary, &["worktree", "add", "-q", "-b", b, &t.display().to_string()]).unwrap();
        t
    };

    let a = tree("a");
    let r = deps::ensure(&ctx, &a, Options::default(), &mut |l| eprintln!("A: {l}")).unwrap();
    let Done::Installed { copy: first_copy, stored: true, .. } = r[0].done.clone() else { panic!("{r:?}") };
    let store = deps::store::Store::new(&root.join("data/deps"), "fixture");
    assert!(deps::packages::read(&store).packages.contains_key("typescript@5.9.2"));

    let b = tree("b");
    std::fs::write(b.join("package.json"), &pkg2).unwrap();
    std::fs::write(b.join("yarn.lock"), &lock2).unwrap();
    let r = deps::ensure(&ctx, &b, Options::default(), &mut |l| eprintln!("B: {l}")).unwrap();
    assert!(matches!(r[0].done, Done::Installed { stored: true, .. }), "{r:?}");
    let summary = r[0].notes.iter().find(|n| n.starts_with("linked ")).unwrap_or_else(|| panic!("{:?}", r[0].notes));
    eprintln!("B: {summary}");

    // The linked packages are the stored files; what changed was installed.
    let stored_ts = store.copy_dir(&first_copy).join("node_modules/typescript/package.json");
    if store.index().method == Some(tasktrail_core::share::Method::Hardlink) {
        assert_eq!(tasktrail_core::share::file_id(&b.join("node_modules/typescript/package.json")), tasktrail_core::share::file_id(&stored_ts));
    }
    // Yarn agrees the tree is what the lockfile asks, and the tools work.
    for line in [
        "yarn check --verify-tree",
        "npx tsc --version",
        "npx semver 7.6.3",
        "node -e \"if (require('semver/package.json').version !== '7.6.3') process.exit(1)\"",
        "node -e \"require('is-number'); require('chalk'); require('debug')('x')\"",
        "node -e \"require('esbuild').transformSync('let a: number = 1', { loader: 'ts' })\"",
    ] {
        let (ok, out) = run(&b, line);
        assert!(ok, "{line} in B:\n{out}");
    }
    // The first copy and worktree A are as they were.
    assert!(store.healthy(&first_copy), "the stored copy wasn't written to");
    let (ok, out) = run(&a, "node -e \"if (require('semver/package.json').version !== '7.6.0') process.exit(1)\"");
    assert!(ok, "{out}");
    let _ = std::fs::remove_dir_all(&root);
}
