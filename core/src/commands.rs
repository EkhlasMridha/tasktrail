//! What a shell command really does, for the rules (rules.rs): the command another one
//! starts (`env git push`), the files it writes (`cp a b`, `sed -i`), and git spelled
//! another way (an alias, `checkout main`, `-C` to another repo). Best effort: a script
//! the agent runs isn't read.

use crate::rules::{program, words};

/// A command that another one runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inner {
    pub words: Vec<String>,
    /// `NAME=value` set for it.
    pub sets: Vec<String>,
    /// The outer command is one that only reads (`fd -x rm`): the inner one must be
    /// allowed on its own.
    pub alone: bool,
}

/// What `env`, `time`, `xargs`, `find -exec` and the like start.
pub fn inner(ws: &[String]) -> Option<Inner> {
    let (first, rest) = ws.split_first()?;
    let some = |words: &[String]| (!words.is_empty()).then(|| Inner { words: words.to_vec(), sets: vec![], alone: false });
    // Skips a wrapper's own options; `valued` ones take the next word.
    let after = |valued: &[&str]| {
        let mut i = 0;
        while i < rest.len() && rest[i].starts_with('-') && rest[i].len() > 1 {
            i += if valued.contains(&rest[i].as_str()) { 2 } else { 1 };
        }
        &rest[i.min(rest.len())..]
    };
    match program(first).as_str() {
        "do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!" | "{" | "&" | "." => some(rest),
        "command" | "builtin" | "exec" | "nohup" | "setsid" | "winpty" | "call" => some(after(&["-a"])),
        "time" => some(after(&["-f", "-o"])),
        "nice" | "ionice" => some(after(&["-n", "-c"])),
        "stdbuf" => some(after(&["-i", "-o", "-e"])),
        "sudo" | "doas" => some(after(&["-u", "-g"])),
        "timeout" => some(after(&["-s", "-k", "--signal", "--kill-after"]).get(1..)?),
        "xargs" => some(after(&["-I", "-n", "-P", "-L", "-d", "-a", "-s", "-E"])),
        "eval" | "iex" | "invoke-expression" => some(&words(&rest.join(" "))),
        "env" => {
            if let Some(at) = rest.iter().position(|w| w == "-S" || w == "--split-string") {
                return some(&words(&rest[at + 1..].join(" ")));
            }
            let mut left = after(&["-u", "--unset", "-C", "--chdir"]);
            let mut sets = vec![];
            while let Some(w) = left.first().filter(|w| crate::rules::is_assignment(w)) {
                sets.push(w.clone());
                left = &left[1..];
            }
            some(left).map(|i| Inner { sets, ..i })
        }
        "find" | "fd" | "fdfind" => {
            let at = rest.iter().position(|w| matches!(w.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir" | "-x" | "-X" | "--exec" | "--exec-batch"))?;
            let end = rest[at + 1..].iter().position(|w| matches!(w.as_str(), ";" | "\\;" | "+" | "\\")).map_or(rest.len(), |e| at + 1 + e);
            // What it finds is under where it looks.
            let from = searched(rest);
            let found: Vec<String> = rest[at + 1..end].iter().map(|w| if w == "{}" { from.to_string() } else { w.clone() }).collect();
            some(&found).map(|i| Inner { alone: true, ..i })
        }
        "rg" => {
            let at = rest.iter().position(|w| w == "--pre" || w.starts_with("--pre="))?;
            let run = rest[at].strip_prefix("--pre=").map(str::to_string).or_else(|| rest.get(at + 1).cloned())?;
            Some(Inner { words: vec![run], sets: vec![], alone: true })
        }
        _ => None,
    }
}

/// The folder `find` looks in.
fn searched(rest: &[String]) -> &str {
    rest.first().map(String::as_str).filter(|w| !w.starts_with(['-', '(', '!'])).unwrap_or(".")
}

/// The words that aren't options, and the values of the options asked for.
fn operands<'a>(rest: &'a [String], valued: &[&str], wanted: &[&str]) -> (Vec<&'a str>, Vec<&'a str>) {
    let (mut plain, mut values, mut i, mut ended) = (vec![], vec![], 0, false);
    while i < rest.len() {
        let w = rest[i].as_str();
        i += 1;
        if ended || w == "-" || !w.starts_with('-') {
            plain.push(w);
        } else if w == "--" {
            ended = true;
        } else if let Some((name, value)) = w.split_once('=').filter(|_| w.starts_with("--")) {
            if wanted.contains(&name) {
                values.push(value);
            }
        } else if valued.contains(&w) || wanted.contains(&w) {
            if let Some(v) = rest.get(i) {
                if wanted.contains(&w) {
                    values.push(v.as_str());
                }
            }
            i += 1;
        } else if let Some(v) = wanted.iter().filter(|o| o.len() == 2).find_map(|o| w.strip_prefix(*o)) {
            // `-ofile`
            values.push(v);
        }
    }
    (plain, values)
}

/// The files a command writes, moves or deletes, as it names them. A folder stands for
/// what goes into it.
pub fn writes(ws: &[String]) -> Vec<String> {
    let Some((first, rest)) = ws.split_first() else { return vec![] };
    let own = |v: Vec<&str>| v.into_iter().map(str::to_string).collect::<Vec<_>>();
    let all = |valued: &[&str]| own(operands(rest, valued, &[]).0);
    // cmd's own options: `/q`.
    let without_slash = |v: Vec<String>| v.into_iter().filter(|w| !(w.len() == 2 && w.starts_with('/'))).collect::<Vec<_>>();
    // The target of a copy: `-t DIR`, else the last word when there are two.
    let target = |valued: &[&str]| {
        let (plain, dir) = operands(rest, valued, &["-t", "--target-directory"]);
        if !dir.is_empty() {
            own(dir)
        } else if plain.len() > 1 {
            own(plain.last().copied().into_iter().collect())
        } else {
            vec![]
        }
    };
    let prog = program(first);
    let found = match prog.as_str() {
        "cp" | "install" | "ln" if !has_param(rest) => target(&["-m", "-o", "-g", "-S"]),
        "rsync" | "scp" => target(&["-e", "-P", "-i", "-o", "--exclude", "--include"]).into_iter().filter(|t| !is_remote(t)).collect(),
        "mv" if !has_param(rest) => {
            let (plain, dir) = operands(rest, &["-S"], &["-t", "--target-directory"]);
            own([plain, dir].concat())
        }
        "rm" | "rmdir" | "mkdir" | "ri" | "md" if has_param(rest) => powershell(&prog, rest),
        "cp" | "mv" => powershell(&prog, rest),
        "rm" | "rmdir" | "unlink" | "shred" => without_slash(all(&[])),
        "find" if rest.iter().any(|w| w == "-delete") => vec![searched(rest).to_string()],
        "tee" => all(&[]),
        "touch" => all(&["-r", "-d", "-t"]),
        "mkdir" => all(&["-m"]),
        "truncate" => all(&["-s", "-r"]),
        "del" | "erase" | "md" | "rd" => without_slash(all(&[])),
        "copy" | "xcopy" => {
            let v = without_slash(all(&[]));
            if v.len() > 1 { v.last().cloned().into_iter().collect() } else { vec![] }
        }
        "move" | "ren" | "rename" => without_slash(all(&[])),
        "robocopy" => all(&[]).into_iter().skip(1).take(1).collect(),
        "dd" => rest.iter().filter_map(|w| w.strip_prefix("of=")).map(str::to_string).collect(),
        "sort" => own(operands(rest, &["-k", "-t", "-S", "-T"], &["-o", "--output"]).1),
        "tree" => own(operands(rest, &["-L", "-I", "-P"], &["-o"]).1),
        "uniq" => own(operands(rest, &["-f", "-s", "-w"], &[]).0.into_iter().skip(1).collect()),
        "curl" => own(operands(rest, &["-X", "-H", "-d", "-F", "-u", "-A", "-e", "-m", "-w", "-b"], &["-o", "--output"]).1),
        "wget" => own(operands(rest, &[], &["-O", "--output-document", "-P", "--directory-prefix"]).1),
        "sed" => sed(rest),
        "perl" => {
            let short = |w: &&String| w.starts_with('-') && !w.starts_with("--");
            if rest.iter().take_while(short).any(|w| w.trim_start_matches('-').chars().take_while(|c| c.is_ascii_alphabetic()).any(|c| c == 'i')) {
                let script = rest.iter().any(|w| short(&w) && w.ends_with('e'));
                all(&[]).into_iter().skip(usize::from(script)).collect()
            } else {
                vec![]
            }
        }
        "git" => {
            let (_, out) = operands(rest, &["-C", "-c"], &["--output"]);
            own(out)
        }
        _ => powershell(&prog, rest),
    };
    found.into_iter().filter(|p| !matches!(p.as_str(), "" | "-") && !crate::rules::is_null_device(p) && !is_drive(p)).collect()
}

/// The files a command shows, when showing them is all it does: every option is one known
/// to do nothing else, and no path needs the shell to fill it in. `None`: it may do more, or
/// it isn't clear. A search that names no folder is in `.`.
pub fn shows(ws: &[String]) -> Option<Vec<String>> {
    /// What an option takes: nothing, a value, or the text to look for.
    const TEXT: &str = "e";
    let (first, rest) = ws.split_first()?;
    // `./cat` is a program of its own.
    if first.contains(['/', '\\']) {
        return None;
    }
    let prog = program(first);
    // Letters without a value, letters with one, long options without, with one.
    let (flags, valued, long, long_valued): (&str, &str, &[&str], &[&str]) = match prog.as_str() {
        "cd" | "chdir" | "pushd" | "popd" | "set-location" | "sl" | "pwd" | "get-location" | "true" | ":" | "echo" | "printf" | "write-output" | "write-host" => return Some(vec![]),
        "cat" => ("nAbsetTvEu", "", &["--number", "--show-all"], &[]),
        "nl" => ("", "bnwsv", &[], &[]),
        "wc" => ("lwcmL", "", &["--lines", "--words", "--bytes", "--chars"], &[]),
        "head" | "tail" => ("qvfF0123456789", "nc", &[], &["--lines", "--bytes"]),
        "ls" => ("lahrtSRF1dAsicgGopX", "", &["--all", "--recursive", "--human-readable", "--color"], &["--color", "--time-style"]),
        "sed" => ("nE", "", &[], &[]),
        "grep" | "egrep" | "fgrep" => (
            "rRniIlLcvwxEFGPHhoqsabT",
            "ABCmed",
            &["--recursive", "--line-number", "--ignore-case", "--files-with-matches", "--files-without-match", "--count", "--invert-match", "--word-regexp", "--extended-regexp", "--fixed-strings", "--only-matching", "--with-filename", "--no-filename", "--color", "--text"],
            &["--include", "--exclude", "--exclude-dir", "--context", "--after-context", "--before-context", "--max-count", "--regexp", "--color", "--binary-files"],
        ),
        "rg" => (
            "niIlcvwxFSsoNHuUPpa0",
            "ABCmetTgMjr",
            &["--files", "--hidden", "--no-ignore", "--line-number", "--no-line-number", "--ignore-case", "--smart-case", "--case-sensitive", "--files-with-matches", "--count", "--count-matches", "--invert-match", "--word-regexp", "--fixed-strings", "--only-matching", "--multiline", "--heading", "--no-heading", "--with-filename", "--no-filename", "--json", "--stats", "--vimgrep", "--pcre2", "--text", "--trim"],
            &["--glob", "--iglob", "--type", "--type-not", "--context", "--after-context", "--before-context", "--max-count", "--max-columns", "--regexp", "--color", "--sort", "--max-depth", "--replace"],
        ),
        "get-content" | "gc" | "get-childitem" | "gci" => return powershell_shows(&prog, rest),
        _ => return None,
    };
    let (mut files, mut given, mut i, mut ended) = (vec![], false, 0, false);
    let mut recursive = false;
    while i < rest.len() {
        let w = rest[i].as_str();
        i += 1;
        if ended || w == "-" || !w.starts_with('-') {
            files.push(w);
        } else if w == "--" {
            ended = true;
        } else if w.starts_with("--") {
            let (name, value) = w.split_once('=').map_or((w, None), |(n, v)| (n, Some(v)));
            given |= matches!(name, "--regexp" | "--files");
            recursive |= name == "--recursive";
            match value {
                Some(_) if long_valued.contains(&name) => {}
                None if long.contains(&name) => {}
                None if long_valued.contains(&name) => i += 1,
                _ => return None,
            }
        } else {
            for (at, c) in w.char_indices().skip(1) {
                recursive |= matches!(c, 'r' | 'R');
                if valued.contains(c) {
                    given |= TEXT.contains(c);
                    if w[at + c.len_utf8()..].is_empty() {
                        i += 1;
                    }
                    break;
                }
                if !flags.contains(c) {
                    return None;
                }
            }
        }
    }
    let searches = matches!(prog.as_str(), "grep" | "egrep" | "fgrep" | "rg");
    if (searches && !given) || prog == "sed" {
        if files.is_empty() {
            return None;
        }
        let text = files.remove(0);
        // Printing lines is all this script does.
        if prog == "sed" && !text.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | 'p' | ';' | ' ')) {
            return None;
        }
    }
    if files.is_empty() && (matches!(prog.as_str(), "ls" | "rg") || searches && recursive) {
        files.push(".");
    }
    plain_paths(files)
}

/// Paths the shell doesn't change; `-` is what comes in.
fn plain_paths(files: Vec<&str>) -> Option<Vec<String>> {
    let odd = |f: &&str| f.contains(['*', '?', '[', ']', '{', '}', '$', '%', '`', '(', ')', ',', '@', '<', '>', '|']);
    if files.iter().any(odd) {
        return None;
    }
    Some(files.into_iter().filter(|f| *f != "-" && !crate::rules::is_null_device(f)).map(str::to_string).collect())
}

fn powershell_shows(prog: &str, rest: &[String]) -> Option<Vec<String>> {
    let (mut files, mut i) = (vec![], 0);
    while i < rest.len() {
        let w = rest[i].to_lowercase();
        i += 1;
        match w.as_str() {
            "-path" | "-literalpath" => {
                files.push(rest.get(i)?.as_str());
                i += 1;
            }
            "-totalcount" | "-head" | "-first" | "-tail" | "-last" | "-encoding" | "-depth" | "-filter" => i += 1,
            "-raw" | "-recurse" | "-force" | "-name" | "-file" | "-directory" => {}
            w if w.starts_with('-') => return None,
            _ => files.push(rest[i - 1].as_str()),
        }
    }
    if files.is_empty() && matches!(prog, "get-childitem" | "gci") {
        return Some(vec![".".into()]);
    }
    plain_paths(files)
}

/// The files a command shows, copies or sends. Only for what a rule denies: a word that is no
/// file does no harm there, but the text a `grep` looks for isn't one of them.
pub fn reads(ws: &[String]) -> Vec<String> {
    let Some((first, rest)) = ws.split_first() else { return vec![] };
    let plain = |valued: &[&str]| -> Vec<&str> {
        let (mut out, mut i) = (vec![], 0);
        while i < rest.len() {
            let w = rest[i].as_str();
            i += if valued.contains(&w.to_lowercase().as_str()) { 2 } else { 1 };
            if !w.starts_with('-') {
                out.push(w);
            }
        }
        out
    };
    // The first word is what to look for or do, unless an option gives it.
    let after_text = |given: &[&str], valued: &[&str]| {
        let has = rest.iter().any(|w| given.contains(&w.to_lowercase().as_str()));
        plain(&[given, valued].concat()).into_iter().skip(usize::from(!has)).collect::<Vec<_>>()
    };
    let found: Vec<&str> = match program(first).as_str() {
        "cat" | "bat" | "tac" | "type" | "gc" | "get-content" | "import-csv" | "head" | "tail" | "less" | "more" | "nl" | "rev" | "sort" | "uniq" | "cut" | "paste" | "column" | "fold" | "xxd"
        | "od" | "hexdump" | "format-hex" | "strings" | "base64" | "certutil" | "openssl" | "diff" | "cmp" | "comm" | "compare-object" | "source" | "." | "tar" | "zip" | "7z" | "compress-archive" => plain(&[]),
        "cp" | "copy" | "copy-item" | "cpi" | "mv" | "move" | "move-item" | "mi" | "ln" | "install" | "scp" | "rsync" | "xcopy" => {
            let mut from = plain(&["-destination", "-t"]);
            if from.len() > 1 && !rest.iter().any(|w| matches!(w.to_lowercase().as_str(), "-destination" | "-t")) {
                from.pop();
            }
            from
        }
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "findstr" | "select-string" | "sls" => {
            after_text(&["-e", "-f", "--regexp", "--file", "-pattern", "--files"], &["-m", "-a", "-b", "-c", "-g", "--glob", "--iglob", "-t", "--type", "--include", "--exclude", "-include", "-exclude", "-context"])
        }
        "sed" | "awk" | "gawk" | "jq" | "yq" | "perl" => after_text(&["-e", "-f"], &["-v", "--arg"]),
        "curl" => {
            let sent = rest.iter().filter_map(|w| w.split_once('@')).filter(|(before, _)| before.is_empty() || before.ends_with('=')).map(|(_, file)| file);
            let given = rest.windows(2).filter(|w| matches!(w[0].as_str(), "-T" | "--upload-file" | "-K" | "--config")).map(|w| w[1].as_str());
            sent.chain(given).collect()
        }
        "git" => {
            let git = git(ws);
            let at = git.as_ref().map_or(rest.len(), |g| ws.len() - g.rest.len());
            match ws.get(at).map(String::as_str) {
                Some("show" | "cat-file") => ws[at + 1..].iter().filter_map(|w| w.split_once(':')).map(|(_, file)| file).collect(),
                Some("diff" | "blame") => ws[at + 1..].iter().map(String::as_str).filter(|w| !w.starts_with('-')).collect(),
                _ => vec![],
            }
        }
        _ => vec![],
    };
    // PowerShell takes `a,b`.
    found.into_iter().flat_map(|w| w.split(',')).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

fn has_param(rest: &[String]) -> bool {
    rest.iter().any(|w| matches!(w.to_lowercase().as_str(), "-path" | "-literalpath" | "-destination" | "-recurse" | "-force"))
}

/// `host:path`, not `C:\path`.
fn is_remote(p: &str) -> bool {
    p.split_once(':').is_some_and(|(h, _)| h.len() > 1)
}

/// PowerShell's `Env:` and `Variable:` aren't files.
fn is_drive(p: &str) -> bool {
    p.split_once(':').is_some_and(|(d, _)| ["env", "variable", "function", "alias", "hklm", "hkcu"].contains(&d.to_lowercase().as_str()))
}

/// The files PowerShell's own commands write.
fn powershell(prog: &str, rest: &[String]) -> Vec<String> {
    // Which of the positional words are files it writes: the first, the second, or both.
    let (first, second) = match prog {
        "set-content" | "add-content" | "out-file" | "new-item" | "ni" | "clear-content" | "remove-item" | "ri" | "rm" | "rmdir" | "mkdir" | "md" | "tee-object" => (true, false),
        "copy-item" | "cpi" | "cp" => (false, true),
        "move-item" | "mi" | "mv" | "rename-item" | "rni" => (true, true),
        "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" | "expand-archive" | "export-csv" => (prog == "export-csv", prog == "expand-archive"),
        _ => return vec![],
    };
    const SWITCHES: [&str; 11] = ["-force", "-recurse", "-append", "-nonewline", "-passthru", "-whatif", "-container", "-noclobber", "-usebasicparsing", "-notypeinformation", "-verbose"];
    let (mut out, mut at, mut i) = (vec![], 0, 0);
    let mut add = |w: &str| out.extend(w.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()));
    while i < rest.len() {
        let w = rest[i].to_lowercase();
        i += 1;
        if w.starts_with('-') && w.len() > 1 {
            // Unix options of the aliases (`-rf`), switches and `-Confirm:$false` take no value.
            if SWITCHES.contains(&w.as_str()) || w.contains(':') || (w.len() <= 3 && prog.len() <= 5) {
                continue;
            }
            let value = rest.get(i);
            i += 1;
            let writes = match w.as_str() {
                "-path" | "-literalpath" | "-filepath" => first,
                "-destination" | "-destinationpath" | "-outfile" => true,
                _ => false,
            };
            if let Some(v) = value.filter(|_| writes) {
                add(v);
            }
            if matches!(w.as_str(), "-path" | "-literalpath" | "-filepath") {
                at = at.max(1);
            }
        } else {
            if at == 0 && first || at == 1 && second {
                add(&rest[i - 1]);
            }
            at += 1;
        }
    }
    out
}

/// `sed -i` changes its files; `w file` in a script writes one.
fn sed(rest: &[String]) -> Vec<String> {
    let in_place = rest.iter().any(|w| w.starts_with("--in-place") || (w.starts_with("-i") || w.starts_with('-') && !w.starts_with("--") && w[1..].chars().all(|c| "nrEsuzi".contains(c)) && w.contains('i')));
    let (mut plain, mut scripts) = operands(rest, &["-f", "--file", "-l"], &["-e", "--expression"]);
    let from_file = rest.iter().any(|w| w == "-f" || w.starts_with("--file"));
    if scripts.is_empty() && !from_file && !plain.is_empty() {
        // macOS: `-i ''`
        if in_place && plain[0].is_empty() {
            plain.remove(0);
        }
        if !plain.is_empty() {
            scripts.push(plain.remove(0));
        }
    }
    let mut out: Vec<String> = scripts.iter().flat_map(|s| sed_writes(s)).collect();
    if in_place {
        out.extend(plain.into_iter().map(str::to_string));
    }
    out
}

/// The files a sed script writes: `w file`, `s/a/b/w file`. One that runs a command (`e`)
/// counts as writing the folder it runs in.
fn sed_writes(script: &str) -> Vec<String> {
    let c: Vec<char> = script.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    // To after the delimiter that ends this section.
    let section = |mut i: usize, end: char| {
        while i < c.len() && c[i] != end {
            i += if c[i] == '\\' { 2 } else { 1 };
        }
        i + 1
    };
    let line = |i: usize| c[i.min(c.len())..].iter().take_while(|c| **c != '\n').collect::<String>();
    while i < c.len() {
        match c[i] {
            '/' => i = section(i + 1, '/'),
            'w' | 'W' => {
                let file = line(i + 1);
                i += 1 + file.chars().count();
                out.push(file.trim().trim_end_matches('}').trim().to_string());
            }
            'e' => {
                out.push(".".into());
                i += 1 + line(i + 1).chars().count();
            }
            's' | 'y' if i + 1 < c.len() => {
                let end = c[i + 1];
                i = section(section(i + 2, end), end);
                while i < c.len() && !matches!(c[i], ';' | '\n' | '}' | ' ') {
                    match c[i] {
                        'w' => {
                            let file = line(i + 1);
                            i += file.chars().count();
                            out.push(file.trim().to_string());
                        }
                        'e' => out.push(".".into()),
                        _ => {}
                    }
                    i += 1;
                }
            }
            // Text to add, a label or a file to read: to the end of the line.
            'a' | 'i' | 'c' | 'b' | 't' | 'T' | ':' | 'r' | 'R' | '#' => {
                let to = c[i..].iter().position(|x| *x == '\n' || (*x == ';' && matches!(c[i], 'b' | 't' | 'T' | ':'))).unwrap_or(c.len() - i);
                i += to + 1;
            }
            _ => i += 1,
        }
    }
    out
}

// --- git -----------------------------------------------------------------------------------

/// A git command taken apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Git {
    /// The folders `-C`, `--work-tree` and `--git-dir` name, in order.
    pub dirs: Vec<String>,
    /// Aliases it defines for itself (`-c alias.p=push`).
    pub aliases: Vec<(String, String)>,
    /// The subcommand and what follows.
    pub rest: Vec<String>,
}

pub fn git(ws: &[String]) -> Option<Git> {
    if program(ws.first()?) != "git" {
        return None;
    }
    let mut g = Git::default();
    let mut i = 1;
    while i < ws.len() && ws[i].starts_with('-') {
        let w = ws[i].as_str();
        let (name, value) = match w.split_once('=') {
            Some((n, v)) if w.starts_with("--") => (n, Some(v.to_string())),
            _ if matches!(w, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" | "--config-env" | "--super-prefix") => {
                i += 1;
                (w, ws.get(i).cloned())
            }
            _ => (w, None),
        };
        i += 1;
        let Some(value) = value else { continue };
        match name {
            "-C" | "--work-tree" | "--git-dir" => g.dirs.push(value),
            "-c" => {
                if let Some((key, v)) = value.split_once('=') {
                    if let Some(alias) = key.to_lowercase().strip_prefix("alias.") {
                        g.aliases.push((alias.to_string(), v.to_string()));
                    }
                }
            }
            _ => {}
        }
    }
    g.rest = ws[i.min(ws.len())..].to_vec();
    Some(g)
}

/// git's own subcommands that agents use: only another word can be an alias.
const KNOWN: &[&str] = &[
    "add", "am", "apply", "archive", "bisect", "blame", "branch", "bundle", "cat-file", "check-attr", "check-ignore", "checkout", "cherry", "cherry-pick", "clean", "clone",
    "commit", "commit-tree", "config", "count-objects", "describe", "diff", "diff-files", "diff-index", "diff-tree", "difftool", "fetch", "for-each-ref", "format-patch",
    "fsck", "gc", "grep", "hash-object", "help", "init", "log", "ls-files", "ls-remote", "ls-tree", "merge", "merge-base", "merge-file", "merge-tree", "mergetool", "mv",
    "name-rev", "notes", "prune", "pull", "push", "range-diff", "read-tree", "rebase", "reflog", "remote", "replace", "rerere", "reset", "restore", "rev-list", "rev-parse",
    "revert", "rm", "send-pack", "shortlog", "show", "show-branch", "show-ref", "sparse-checkout", "stash", "status", "submodule", "subtree", "switch", "symbolic-ref", "tag",
    "update-index", "update-ref", "var", "verify-commit", "version", "whatchanged", "worktree", "write-tree",
];

pub fn is_known(sub: &str) -> bool {
    KNOWN.contains(&sub)
}

/// The plain command another spelling comes down to, as the rules name it: `checkout main`
/// is `switch`. `exists`: whether a path is there.
pub fn git_means(rest: &[String], exists: impl Fn(&str) -> bool) -> Option<&'static str> {
    let (sub, args) = rest.split_first()?;
    let has = |list: &[&str]| args.iter().take_while(|a| *a != "--").any(|a| list.contains(&a.as_str()));
    let plain: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-') || *a == "-").collect();
    match sub.as_str() {
        "checkout" => {
            let new = has(&["-b", "-B", "--orphan", "--detach", "-d", "-t", "--track"]);
            // One word that is no file here is a branch or a commit.
            let other = !args.iter().any(|a| matches!(a.as_str(), "--" | "--ours" | "--theirs")) && plain.len() == 1 && !matches!(plain[0], "HEAD" | "@") && !plain[0].contains(['*', ':']) && !exists(plain[0]);
            (new || other).then_some("switch")
        }
        "reset" => has(&["--hard", "--merge", "--keep"]).then_some("reset --hard"),
        "branch" => has(&["-d", "-D", "--delete", "-m", "-M", "--move", "-f", "--force", "-df", "-fd", "-mf"]).then_some("branch -D"),
        "update-ref" => Some("branch -D"),
        "symbolic-ref" => (plain.len() > 1 || has(&["-d", "--delete"])).then_some("switch"),
        "fetch" => plain.iter().skip(1).any(|r| r.split_once(':').is_some_and(|(_, to)| !to.is_empty() && !to.starts_with("refs/remotes/"))).then_some("branch -D"),
        "send-pack" => Some("push"),
        "subtree" => (plain.first() == Some(&"push")).then_some("push"),
        _ => None,
    }
}

/// Whether a git command only looks (or fetches).
pub fn git_reads(rest: &[String]) -> bool {
    let Some((sub, args)) = rest.split_first() else { return true };
    let plain: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    let has = |list: &[&str]| args.iter().any(|a| list.contains(&a.as_str()));
    match sub.as_str() {
        "status" | "log" | "diff" | "show" | "blame" | "grep" | "ls-files" | "ls-tree" | "rev-parse" | "rev-list" | "merge-base" | "describe" | "shortlog" | "cat-file" | "for-each-ref"
        | "show-ref" | "show-branch" | "name-rev" | "var" | "check-ignore" | "check-attr" | "ls-remote" | "help" | "version" | "count-objects" | "diff-tree" | "diff-index" | "diff-files"
        | "range-diff" | "cherry" | "whatchanged" | "fsck" | "merge-tree" | "fetch" | "archive" | "format-patch" | "verify-commit" => true,
        "config" => has(&["--get", "--get-all", "--get-regexp", "--list", "-l", "list", "get"]) || plain.len() == 1,
        "branch" => plain.is_empty() || has(&["--list", "--contains", "--merged", "--no-merged", "-a", "-r"]),
        "tag" => plain.is_empty() || has(&["-l", "--list", "--contains", "--merged"]),
        "remote" => plain.first().is_none_or(|p| matches!(*p, "show" | "get-url")),
        "stash" | "worktree" => plain.first().is_some_and(|p| matches!(*p, "list" | "show")),
        "reflog" => !plain.first().is_some_and(|p| matches!(*p, "expire" | "delete")),
        "submodule" => plain.first().is_none_or(|p| *p == "status"),
        "apply" => has(&["--check", "--stat", "--numstat", "--summary"]) && !has(&["--apply"]),
        "notes" | "bundle" => plain.first().is_none_or(|p| matches!(*p, "list" | "show" | "verify")),
        _ => false,
    }
}

// --- the text of a command line ------------------------------------------------------------

/// A command line without its comments and without the text of its here-documents, which
/// isn't run; commands in one that is (`bash <<EOF`, `$( )` in an unquoted one) are kept,
/// as lines of their own.
pub fn without_text(line: &str) -> String {
    if !line.contains("<<") && !line.contains('#') && !line.contains("@'") && !line.contains("@\"") {
        return line.to_string();
    }
    let c: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut run: Vec<String> = vec![];
    // What each open `"` or `$(` is in; a `'` ends at the next one.
    let mut stack: Vec<char> = vec![];
    let mut waiting: Vec<(String, bool)> = vec![];
    let mut start = 0;
    let mut i = 0;
    while i < c.len() {
        let quoted = stack.last() == Some(&'"');
        let next = c.get(i + 1).copied();
        match c[i] {
            '\'' if !quoted => {
                let end = c[i + 1..].iter().position(|x| *x == '\'').map_or(c.len() - 1, |p| i + 1 + p);
                // PowerShell's `@'` … `'@`, text too.
                let end = if i > 0 && c[i - 1] == '@' && matches!(next, Some('\n' | '\r')) { here_string(&c, i + 1, '\'').unwrap_or(end) } else { end };
                if c[i..=end].contains(&'\n') && i > 0 && c[i - 1] == '@' {
                    out.push('_');
                } else {
                    out.extend(&c[i..=end]);
                }
                i = end + 1;
                continue;
            }
            '"' if !quoted && i > 0 && c[i - 1] == '@' && matches!(next, Some('\n' | '\r')) => {
                if let Some(end) = here_string(&c, i + 1, '"') {
                    out.push('_');
                    run.extend(substitutions(&c[i + 1..end].iter().collect::<String>()));
                    i = end + 1;
                    continue;
                }
                stack.push('"');
            }
            '"' if quoted => {
                stack.pop();
            }
            '"' => stack.push('"'),
            '$' if next == Some('(') => {
                stack.push('(');
                out.push_str("$(");
                i += 2;
                continue;
            }
            '(' if !quoted => stack.push('('),
            ')' if !quoted && stack.last() == Some(&'(') => {
                stack.pop();
            }
            '#' if !quoted && (i == 0 || c[i - 1].is_whitespace() || c[i - 1] == ';') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '<' if !quoted && next == Some('<') && c.get(i + 2) != Some(&'<') && (i == 0 || c[i - 1] != '<') => {
                if let Some(d) = delimiter(&c[i + 2..]) {
                    waiting.push(d);
                }
            }
            '\n' => {
                let intro: String = c[start..i].iter().collect();
                start = i + 1;
                for (word, plain) in std::mem::take(&mut waiting) {
                    let Some((body, after)) = body(&c, start, &word) else { break };
                    let shell = words(&intro.replace(['|', ';', '&', '(', ')'], " ")).iter().any(|w| matches!(program(w).as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh" | "cmd" | "powershell" | "pwsh"));
                    if shell {
                        run.push(body);
                    } else if plain {
                        run.extend(substitutions(&body));
                    }
                    start = after;
                }
                out.push('\n');
                i = start;
                continue;
            }
            _ => {}
        }
        out.push(c[i]);
        i += 1;
    }
    for r in run {
        // First, so that a quote left open in the line itself doesn't swallow it.
        out = format!("{r}\n{out}");
    }
    out
}

/// A here-document's word, and whether its text is expanded (the word isn't quoted).
fn delimiter(c: &[char]) -> Option<(String, bool)> {
    let rest: Vec<char> = c.iter().copied().skip_while(|c| matches!(c, '-' | '~')).skip_while(|c| *c == ' ').collect();
    let quote = rest.first().copied().filter(|c| matches!(c, '\'' | '"' | '\\'));
    let word: String = rest.iter().skip(usize::from(quote.is_some())).take_while(|c| c.is_alphanumeric() || **c == '_' || **c == '-').collect();
    (!word.is_empty()).then_some((word, quote.is_none()))
}

/// The lines up to the one that is only `word`, and where the text goes on after it.
fn body(c: &[char], start: usize, word: &str) -> Option<(String, usize)> {
    let mut at = start;
    while at < c.len() {
        let end = c[at..].iter().position(|x| *x == '\n').map_or(c.len(), |p| at + p);
        if c[at..end].iter().collect::<String>().trim() == word {
            return Some((c[start..at].iter().collect(), (end + 1).min(c.len())));
        }
        at = end + 1;
    }
    None
}

/// Where PowerShell's here-string ends: at the `@` of a line that begins with `'@`.
fn here_string(c: &[char], start: usize, quote: char) -> Option<usize> {
    (start..c.len().saturating_sub(2)).find(|i| c[*i] == '\n' && c[i + 1] == quote && c[i + 2] == '@').map(|i| i + 2)
}

/// The commands in `$( )` and backticks.
fn substitutions(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (vec![], 0);
    while i < c.len() {
        if c[i] == '$' && c.get(i + 1) == Some(&'(') {
            let (inner, end) = crate::rules::until_close(&c, i + 2);
            out.push(inner);
            i = end;
        } else if c[i] == '`' {
            let end = c[i + 1..].iter().position(|x| *x == '`').map_or(c.len(), |p| i + 1 + p);
            out.push(c[i + 1..end].iter().collect());
            i = end;
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(line: &str) -> Vec<String> {
        writes(&words(line))
    }

    #[test]
    fn what_commands_write() {
        for (line, want) in [
            ("cp a b/c", vec!["b/c"]),
            ("cp -r a b ../out", vec!["../out"]),
            ("cp -t ../out a b", vec!["../out"]),
            ("mv a ../b", vec!["a", "../b"]),
            ("rm -rf x y", vec!["x", "y"]),
            ("tee -a log", vec!["log"]),
            ("tee", vec![]),
            ("sed -i 's/a/b/' x y", vec!["x", "y"]),
            ("sed -i.bak -e s/a/b/ x", vec!["x"]),
            ("sed -n 5,10p x", vec![]),
            ("sed -n '/foo w bar/p' x", vec![]),
            ("sed 's/we/wide/g' x", vec![]),
            ("sed -n 'w out.txt' x", vec!["out.txt"]),
            ("sed -n '/a/w out.txt' x", vec!["out.txt"]),
            ("sed 's/a/b/gw out.txt' x", vec!["out.txt"]),
            ("sort -o out in", vec!["out"]),
            ("sort -oout in", vec!["out"]),
            ("sort --output=out in", vec!["out"]),
            ("sort -k 2 in", vec![]),
            ("uniq in out", vec!["out"]),
            ("curl -so out http://x", vec![]),
            ("curl -s -o out http://x", vec!["out"]),
            ("git diff --output=x", vec!["x"]),
            ("perl -pi -e s/a/b/ x", vec!["x"]),
            ("dd if=a of=b", vec!["b"]),
            ("Set-Content -Path x -Value y", vec!["x"]),
            ("Set-Content x y", vec!["x"]),
            ("Out-File -Append -FilePath x", vec!["x"]),
            ("Copy-Item a -Destination b -Force", vec!["b"]),
            ("Copy-Item -Path a b", vec!["b"]),
            ("Copy-Item a b -Recurse", vec!["b"]),
            ("Move-Item a b", vec!["a", "b"]),
            ("Remove-Item -Recurse -Force x,y", vec!["x", "y"]),
            ("Remove-Item Env:FOO", vec![]),
            ("New-Item -ItemType Directory -Force -Path x", vec!["x"]),
            ("del /q x", vec!["x"]),
            ("rmdir /s /q x", vec!["x"]),
            ("cat a b", vec![]),
            ("rm -f /dev/null", vec![]),
        ] {
            assert_eq!(w(line), want, "{line}");
        }
    }

    #[test]
    fn what_commands_read() {
        for (line, want) in [
            ("cat a b", vec!["a", "b"]),
            ("head -n 5 a", vec!["5", "a"]),
            ("Get-Content -Path a,b -Raw", vec!["a", "b"]),
            ("grep -n x a", vec!["a"]),
            ("grep -A 2 x a", vec!["a"]),
            ("grep -e x a", vec!["a"]),
            ("rg -g '!b' x", vec![]),
            ("Select-String -Pattern x -Path a", vec!["a"]),
            ("sed -n 5p a", vec!["a"]),
            ("jq .x a", vec!["a"]),
            ("cp a b", vec!["a"]),
            ("cp -t out a b", vec!["a", "b"]),
            ("Copy-Item a -Destination b", vec!["a"]),
            (". a", vec!["a"]),
            ("curl -d @a -F f=@b me@c http://x", vec!["a", "b"]),
            ("git -C r show HEAD:a", vec!["a"]),
            ("git diff -- a", vec!["a"]),
            ("git add a", vec![]),
            ("ls a", vec![]),
            ("echo a", vec![]),
            ("rm a", vec![]),
        ] {
            assert_eq!(reads(&words(line)), want, "{line}");
        }
    }

    #[test]
    fn commands_that_start_another() {
        let i = |line: &str| inner(&words(line)).map(|i| i.words.join(" "));
        for line in ["env git push", "env -u X A=b git push", "env -S 'git push'", "command git push", "nohup git push", "time -p git push", "timeout -k 5 60 git push", "xargs -n 1 git push", "do git push", "eval 'git push'", "find . -exec git push +", "fd x -x git push"] {
            assert_eq!(i(line).as_deref(), Some("git push"), "{line}");
        }
        assert_eq!(inner(&words("env GIT_DIR=x git log")).unwrap().sets, ["GIT_DIR=x"]);
        for line in ["env", "git push", "find . -name x", "timeout 5"] {
            assert_eq!(i(line), None, "{line}");
        }
    }

    #[test]
    fn git_by_another_name() {
        let means = |line: &str| git_means(&git(&words(line)).unwrap().rest, |p| p == "src/a.rs" || p == ".");
        for line in ["git checkout main", "git checkout -q main", "git checkout -b x", "git checkout -", "git symbolic-ref HEAD refs/heads/x"] {
            assert_eq!(means(line), Some("switch"), "{line}");
        }
        for line in ["git checkout -- gone.rs", "git checkout src/a.rs", "git checkout .", "git checkout main -- x", "git checkout --ours gone.rs", "git checkout HEAD x", "git branch new", "git fetch origin", "git fetch origin a:refs/remotes/origin/a", "git reset HEAD x", "git symbolic-ref --short HEAD"] {
            assert_eq!(means(line), None, "{line}");
        }
        assert_eq!(means("git reset -q --hard"), Some("reset --hard"));
        assert_eq!((means("git update-ref refs/heads/x y"), means("git branch --force x y"), means("git fetch . a:b")), (Some("branch -D"), Some("branch -D"), Some("branch -D")));
        assert_eq!(means("git subtree push -P x origin y"), Some("push"));
        let g = git(&words("git -C ../x -c alias.p=push --git-dir=y p -f")).unwrap();
        assert_eq!((g.dirs, g.aliases, g.rest), (vec!["../x".to_string(), "y".into()], vec![("p".to_string(), "push".to_string())], vec!["p".to_string(), "-f".into()]));
        for line in ["git log", "git apply --check x", "git branch -a", "git branch", "git config user.name", "git worktree list", "git stash list", "git remote -v"] {
            assert!(git_reads(&git(&words(line)).unwrap().rest), "{line}");
        }
        for line in ["git commit -m x", "git branch x", "git config user.name x", "git stash", "git add ."] {
            assert!(!git_reads(&git(&words(line)).unwrap().rest), "{line}");
        }
    }

    #[test]
    fn text_that_isnt_run_is_left_out() {
        let t = |s: &str| without_text(s);
        assert_eq!(t("cat > a <<'EOF'\ngit push\nit's\nEOF\nls"), "cat > a <<'EOF'\nls");
        assert_eq!(t("git commit -m \"$(cat <<'EOF'\ngit push\nEOF\n)\""), "git commit -m \"$(cat <<'EOF'\n)\"");
        assert!(t("bash <<EOF\ngit push\nEOF").contains("git push"));
        assert!(t("cat <<EOF | sh\ngit push\nEOF").contains("git push"));
        assert!(t("cat <<EOF\n$(git push)\nEOF").contains("git push"));
        assert_eq!(t("cat <<EOF\ngit push"), "cat <<EOF\ngit push", "never closed: nothing is left out");
        assert_eq!(t("echo \"<<X\"\ngit push\nX"), "echo \"<<X\"\ngit push\nX", "in quotes it is no here-document");
        assert_eq!(t("ls # don't\ngit push"), "ls \ngit push");
        assert_eq!(t("echo 'a # b' \"c # d\" e#f"), "echo 'a # b' \"c # d\" e#f");
        assert_eq!(t("$m = @'\ngit push\n'@\ngit commit -m $m"), "$m = @_\ngit commit -m $m");
        assert_eq!(t("cat <<< x\ngit push"), "cat <<< x\ngit push");
    }
}
