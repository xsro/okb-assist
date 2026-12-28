//! 仅在给定的 TeX 文件表内做静态清洗，不运行 TeX，也不访问文件系统。

use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct Cleaned {
    pub main_file: String,
    pub text: String,
    /// 控制序列（含反斜线）→ {args, body}。
    pub macros: Value,
    /// 每个输出行首个非空片段的 {output_line, file, source_line}，行号从 1 开始。
    pub sourcemap: Value,
    pub warnings: Vec<String>,
}

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_GROUP: usize = 16 * 1024;
const MAX_DEPTH: usize = 24;
const MAX_EXPANSIONS: usize = 20_000;

/// 按包内的 POSIX 相对路径解析；允许返回上一级，但绝不越过包根。
fn relative(base: &str, name: &str) -> Option<String> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let mut parts = Vec::new();
    for part in base.split('/').chain(name.split('/')) {
        match part {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    let path = parts.join("/");
    (!path.is_empty() && path.len() <= 1024).then_some(path)
}

/// 保留换行，避免删除注释后源行号偏移。成对的反斜线不会转义百分号。
fn uncomment(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.trim_start_matches('\u{feff}').lines() {
        let mut escaped = false;
        let end = line.bytes().position(|b| {
            let comment = !escaped && b == b'%';
            escaped = !escaped && b == b'\\';
            comment
        });
        out.push_str(line[..end.unwrap_or(line.len())].trim_end());
        out.push('\n');
    }
    if !src.ends_with('\n') {
        out.pop();
    }
    out
}

fn is_tex(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(ext.to_ascii_lowercase().as_str(), "tex" | "ltx" | "latex")
    })
}

pub fn clean(files: &BTreeMap<String, String>) -> Result<Cleaned, String> {
    let mut sources = BTreeMap::new();
    let mut bytes = 0;
    for (name, src) in files {
        if !is_tex(name) {
            continue;
        }
        let Some(path) = relative("", name) else {
            continue;
        };
        bytes += src.len();
        if bytes > MAX_BYTES {
            return Err("TeX 源文件总大小超限".into());
        }
        if sources.insert(path.clone(), uncomment(src)).is_some() {
            return Err(format!("TeX 文件路径重复: {path}"));
        }
    }
    // 同分时优先浅层目录，再按文件名升序，避免依赖压缩包内的条目顺序。
    let main_file = sources
        .iter()
        .min_by_key(|(path, src)| {
            let name = path.rsplit('/').next().unwrap_or_default();
            (
                !src.contains("\\begin{document}"),
                !src.contains("\\documentclass"),
                !name.eq_ignore_ascii_case("main.tex"),
                path.matches('/').count(),
            )
        })
        .map(|(path, _)| path.clone())
        .ok_or("未找到可用的 .tex 文件")?;

    let mut cleaner = Cleaner::default();
    cleaner.merge(&sources, &main_file)?;
    Ok(Cleaned {
        main_file,
        text: cleaner.text,
        macros: Value::Object(
            cleaner
                .defs
                .into_iter()
                .map(|(name, def)| (name, json!({"args": def.args, "body": def.body})))
                .collect(),
        ),
        sourcemap: Value::Array(cleaner.map),
        warnings: cleaner.warnings,
    })
}

/// 取一个控制词或转义字符，防止把 `\\input` 的第二个反斜线当作命令起点。
fn command(s: &str) -> (&str, &str) {
    let rest = &s[1..];
    if rest.starts_with('\n') {
        return s.split_at(1);
    }
    let n = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphabetic() || *b == b'@')
        .count();
    s.split_at(
        1 + if n == 0 {
            rest.chars().next().map_or(0, char::len_utf8)
        } else {
            n
        },
    )
}

/// 仅在括号配平时移动游标；限制单次向前探测的长度。
fn group<'a>(cursor: &mut &'a str, open: u8, close: u8) -> Option<&'a str> {
    let s = cursor.trim_start();
    if s.as_bytes().first() != Some(&open) {
        return None;
    }
    let mut depth = 0;
    let mut escaped = false;
    for (i, b) in s.bytes().take(MAX_GROUP).enumerate() {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                *cursor = &s[i + 1..];
                return Some(&s[1..i]);
            }
        }
    }
    None
}

fn braces<'a>(cursor: &mut &'a str) -> Option<&'a str> {
    group(cursor, b'{', b'}')
}

struct Definition {
    args: usize,
    body: String,
}

/// 只识别无默认值、至多三个顺序参数的简单宏。
fn definition<'a>(cmd: &str, mut s: &'a str) -> Option<(&'a str, Definition, &'a str)> {
    s = s.trim_start_matches('*').trim_start();
    let name = if s.starts_with('\\') {
        let (name, rest) = command(s);
        s = rest;
        name
    } else {
        braces(&mut s)?
    };
    if name.len() < 2 || !name.starts_with('\\') || !command(name).1.is_empty() {
        return None;
    }
    let args = if cmd == "\\def" {
        let mut n = 0;
        for token in ["#1", "#2", "#3"] {
            let Some(rest) = s.strip_prefix(token) else {
                break;
            };
            s = rest;
            n += 1;
        }
        n
    } else {
        group(&mut s, b'[', b']')
            .unwrap_or("0")
            .parse::<usize>()
            .ok()?
    };
    if args > 3 {
        return None;
    }
    let body = braces(&mut s)?.to_owned();
    Some((name, Definition { args, body }, s))
}

#[derive(Default)]
struct Cleaner {
    stack: Vec<String>,
    defs: BTreeMap<String, Definition>,
    text: String,
    map: Vec<Value>,
    warnings: Vec<String>,
    visited: usize,
    expansions: usize,
    includes: usize,
}

impl Cleaner {
    fn warn(&mut self, message: String) {
        if self.warnings.len() < 100 {
            self.warnings.push(message);
        }
    }

    fn merge(&mut self, files: &BTreeMap<String, String>, path: &str) -> Result<(), String> {
        if self.stack.iter().any(|p| p == path) || self.stack.len() >= MAX_DEPTH {
            self.warn(format!("跳过循环或过深的 TeX 引用: {path}"));
            return Ok(());
        }
        let Some(src) = files.get(path) else {
            self.warn(format!("未找到引用的 TeX 文件: {path}"));
            return Ok(());
        };
        self.includes += 1;
        self.visited += src.len();
        if self.includes > 4096 || self.visited > MAX_BYTES * 2 {
            return Err("TeX 合并大小或次数超限".into());
        }
        self.stack.push(path.to_owned());
        self.scan(files, path, src, 1, 0)?;
        self.stack.pop();
        Ok(())
    }

    fn emit(&mut self, path: &str, line: usize, part: &str) -> Result<(), String> {
        if part == "\n" {
            if !self.text.is_empty() && !self.text.ends_with('\n') {
                self.text.push('\n');
            }
            return Ok(());
        }
        let part = if self.text.is_empty() || self.text.ends_with('\n') {
            let part = part.trim_start();
            if part.is_empty() {
                return Ok(());
            }
            if self.map.len() >= 200_000 {
                return Err("TeX 输出行数超限".into());
            }
            self.map
                .push(json!({"output_line":self.map.len()+1, "file":path, "source_line":line}));
            part
        } else {
            part
        };
        if self.text.len() + part.len() > MAX_BYTES {
            return Err("TeX 输出大小超限".into());
        }
        self.text.push_str(part);
        Ok(())
    }

    fn scan(
        &mut self,
        files: &BTreeMap<String, String>,
        path: &str,
        mut s: &str,
        mut line: usize,
        depth: usize,
    ) -> Result<(), String> {
        while !s.is_empty() {
            let before = s;
            if let Some(rest) = s.strip_prefix('\n') {
                self.emit(path, line, "\n")?;
                s = rest;
            } else if s.starts_with('\\') {
                let (cmd, rest) = command(s);
                s = rest;
                match cmd {
                    "\\input" | "\\include" if depth == 0 => {
                        let target = braces(&mut s).or_else(|| {
                            let arg = s.trim_start();
                            let n = arg.find(char::is_whitespace).unwrap_or(arg.len());
                            if n == 0 {
                                return None;
                            }
                            s = &arg[n..];
                            Some(&arg[..n])
                        });
                        let base = path.rsplit_once('/').map_or("", |(dir, _)| dir);
                        if let Some(mut child) = target.and_then(|name| relative(base, name.trim()))
                        {
                            if !is_tex(&child) {
                                child.push_str(".tex");
                            }
                            // LaTeX 工程中嵌套引用常以主文件所在目录为基准。
                            let main_dir =
                                self.stack[0].rsplit_once('/').map_or("", |(dir, _)| dir);
                            if let Some(mut primary) =
                                target.and_then(|name| relative(main_dir, name.trim()))
                            {
                                if !is_tex(&primary) {
                                    primary.push_str(".tex");
                                }
                                if files.contains_key(&primary) {
                                    child = primary;
                                }
                            }
                            self.merge(files, &child)?;
                        } else {
                            self.warn(format!("{path}:{line} 跳过不安全或无效的 TeX 引用"));
                        }
                    }
                    "\\DeclareMathOperator" if depth == 0 => {
                        let mut tail = s.trim_start();
                        let star = if let Some(rest) = tail.strip_prefix('*') {
                            tail = rest;
                            "*"
                        } else {
                            ""
                        };
                        if let (Some(name), Some(op)) = (braces(&mut tail), braces(&mut tail)) {
                            self.defs.insert(
                                name.to_owned(),
                                Definition {
                                    args: 0,
                                    body: format!("\\operatorname{star}{{{op}}}"),
                                },
                            );
                            s = tail;
                        } else {
                            self.emit(path, line, cmd)?;
                        }
                    }
                    "\\newcommand" | "\\renewcommand" | "\\providecommand" | "\\def"
                        if depth == 0 =>
                    {
                        if let Some((name, def, tail)) = definition(cmd, s) {
                            if cmd != "\\providecommand" || !self.defs.contains_key(name) {
                                self.defs.insert(name.to_owned(), def);
                            }
                            s = tail;
                        } else {
                            self.emit(path, line, cmd)?;
                        }
                    }
                    "\\begin" | "\\end" => {
                        let mut tail = s;
                        if braces(&mut tail) == Some("document") {
                            s = tail;
                        } else {
                            self.emit(path, line, cmd)?;
                        }
                    }
                    "\\setlength" => {
                        let mut tail = s;
                        if braces(&mut tail).is_some() && braces(&mut tail).is_some() {
                            s = tail;
                        } else {
                            self.emit(path, line, cmd)?;
                        }
                    }
                    "\\documentclass" | "\\usepackage" | "\\geometry" | "\\pagestyle"
                    | "\\thispagestyle" | "\\vspace" | "\\hspace" => {
                        let mut tail = s.trim_start_matches('*');
                        group(&mut tail, b'[', b']');
                        if braces(&mut tail).is_some() {
                            s = tail;
                        } else {
                            self.emit(path, line, cmd)?;
                        }
                    }
                    "\\newpage" | "\\clearpage" | "\\pagebreak" | "\\noindent" | "\\centering"
                    | "\\maketitle" | "\\smallskip" | "\\medskip" | "\\bigskip" => {}
                    _ => {
                        if let Some((expanded, tail)) = self.expand(cmd, s, depth) {
                            self.scan(files, path, &expanded, line, depth + 1)?;
                            s = tail;
                        } else {
                            self.emit(path, line, cmd)?;
                        }
                    }
                }
            } else {
                let n = s.find(['\\', '\n']).unwrap_or(s.len());
                self.emit(path, line, &s[..n])?;
                s = &s[n..];
            }
            if depth == 0 {
                line += before[..before.len() - s.len()]
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count();
            }
        }
        Ok(())
    }

    /// 先按片段检查预算再追加，避免对重复参数直接 replace 产生指数级中间串。
    fn expand<'a>(&mut self, cmd: &str, mut s: &'a str, depth: usize) -> Option<(String, &'a str)> {
        let def = self.defs.get(cmd)?;
        if depth >= 8 || self.expansions >= MAX_EXPANSIONS {
            self.warn(format!("宏展开达到上限，保留 {cmd}"));
            return None;
        }
        let mut args = Vec::new();
        for _ in 0..def.args {
            args.push(braces(&mut s)?);
        }
        self.visited += def.body.len();
        let mut out = String::new();
        let mut body = def.body.as_str();
        while !body.is_empty() {
            let piece = if let Some(rest) = body.strip_prefix('#') {
                let i = rest.as_bytes().first()?.checked_sub(b'1')?;
                let arg = args.get(i as usize)?;
                body = &rest[1..];
                *arg
            } else {
                let n = body.find('#').unwrap_or(body.len());
                let (piece, rest) = body.split_at(n);
                body = rest;
                piece
            };
            if out.len() + piece.len() > MAX_GROUP
                || self.visited + out.len() + piece.len() > MAX_BYTES * 2
            {
                self.warn(format!("宏展开过长，保留 {cmd}"));
                return None;
            }
            out.push_str(piece);
        }
        self.expansions += 1;
        self.visited += out.len();
        Some((out, s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|&(name, text)| (name.into(), text.into()))
            .collect()
    }

    #[test]
    fn main_file_merge_preserves_math_labels_and_source_lines() {
        let result = clean(&sources(&[
            ("main.tex", r"% \documentclass{fake}"),
            (
                "paper/a.tex",
                r"\documentclass[11pt]{article}
\usepackage{amsmath}
\begin{document}
\input{./sections/one}
\clearpage
\end{document}",
            ),
            (
                "paper/sections/one.tex",
                r"% comment
\section{结果}\label{sec:one}
\include{../eq.tex}",
            ),
            (
                "paper/eq.tex",
                r"\begin{equation}x_{1}=\frac{a}{b}\label{eq:a}\end{equation} % trailing",
            ),
        ]))
        .unwrap();
        assert_eq!(result.main_file, "paper/a.tex");
        assert_eq!(
            result.text.trim(),
            r"\section{结果}\label{sec:one}
\begin{equation}x_{1}=\frac{a}{b}\label{eq:a}\end{equation}"
        );
        assert_eq!(
            result.sourcemap[0],
            json!({"output_line":1, "file":"paper/sections/one.tex", "source_line":2})
        );
        assert_eq!(result.sourcemap[1]["file"], "paper/eq.tex");
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn unsafe_missing_and_cyclic_inputs_are_skipped() {
        let result = clean(&sources(&[
            (
                "main.tex",
                r"\input{../other}\input{/other}\input{C:\other}\input{missing}\input{main}ok",
            ),
            ("other.tex", "not included"),
        ]))
        .unwrap();
        assert_eq!(result.text, "ok");
        assert_eq!(result.warnings.len(), 5);
        assert!(clean(&sources(&[("../bad.tex", "bad"), ("x.sty", "x")])).is_err());
    }

    #[test]
    fn macros_expand_nested_arguments_without_partial_name_matches() {
        let result = clean(&sources(&[(
            "main.tex",
            r"\newcommand{\R}{\mathbb{R}}
\def\pair#1#2{(#1,#2)}
\providecommand{\R}{wrong}
$\pair{\R}{x_{2}}$ \Rightarrow 50\% \\% comment",
        )]))
        .unwrap();
        assert_eq!(result.text, r"$(\mathbb{R},x_{2})$ \Rightarrow 50\% \\");
        assert_eq!(result.macros["\\pair"]["args"], 2);
        assert_eq!(result.sourcemap[0]["source_line"], 4);
    }

    #[test]
    fn nested_main_relative_input_and_operator() {
        let result = clean(&sources(&[
            (
                "main.tex",
                r"\documentclass{article}\DeclareMathOperator*{\argmin}{arg\,min}\input{sec/a}",
            ),
            ("sec/a.tex", r"\input{sec/b}"),
            ("sec/b.tex", r"\setlength{\parindent}{0pt}$\argmin_x f(x)$"),
        ]))
        .unwrap();
        assert_eq!(result.text, r"$\operatorname*{arg\,min}_x f(x)$");
    }

    #[test]
    fn recursive_macro_stops_and_preserves_unknown_command() {
        let result = clean(&sources(&[(
            "main.tex",
            r"\newcommand{\loopme}{\loopme}\loopme\unknown{x}",
        )]))
        .unwrap();
        assert_eq!(result.text, r"\loopme\unknown{x}");
        assert!(!result.warnings.is_empty());
    }
}
