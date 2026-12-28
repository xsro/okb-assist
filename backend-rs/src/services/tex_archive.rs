//! arXiv 源码包：只展开普通文件和目录，不执行 TeX，也不恢复归档中的权限。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

use flate2::read::MultiGzDecoder;

const MIB: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 128 * MIB;
const MAX_FILE: u64 = 64 * MIB;
const MAX_TEXT: u64 = 16 * MIB;
const MAX_ENTRIES: usize = 4096;

/// `dest` 必须不存在或为空。全部校验通过后才发布目录；返回以相对路径为键的源码。
pub fn unpack(source: &Path, dest: &Path) -> Result<BTreeMap<String, String>, String> {
    extract(source, dest).map_err(|e| format!("解包 arXiv 源码失败：{e}"))
}

fn extract(source: &Path, dest: &Path) -> io::Result<BTreeMap<String, String>> {
    let file = File::open(source)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_ARCHIVE {
        return Err(io::Error::other("源码包不是普通文件或超过 128 MiB"));
    }
    match dest.symlink_metadata() {
        Ok(m) if m.is_dir() && fs::read_dir(dest)?.next().is_none() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
        _ => return Err(io::Error::other("目标必须是空目录或不存在")),
    }
    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::other("无效目标目录"))?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;

    let mut input = BufReader::new(file);
    let decoded: Box<dyn Read> = if input.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        Box::new(MultiGzDecoder::new(input))
    } else {
        Box::new(input)
    };
    // 限制整个解压流（含 tar 扩展头、填充和尾部），不能只累加条目声明的大小。
    let mut stream = decoded.take(MAX_ARCHIVE + 1);
    let mut prefix = Vec::new();
    stream.by_ref().take(512).read_to_end(&mut prefix)?;
    let is_tar = prefix.contains(&0) || prefix.get(257..262) == Some(b"ustar");
    let mut data = prefix.as_slice().chain(&mut stream);
    let texts = if is_tar {
        let texts = extract_tar(&mut data, staging.path())?;
        // tar 遇到结束块即停止，仍要读完以校验 gzip 校验和及总大小。
        io::copy(&mut data, &mut io::sink())?;
        texts
    } else {
        let mut bytes = Vec::new();
        data.take(MAX_TEXT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_TEXT {
            return Err(io::Error::other("源码文本超过 16 MiB"));
        }
        let text = source_text(&bytes)?;
        // arXiv 也可能返回 PDF、PostScript 或含脚本的 HTML 错误页。
        let start = text.trim_start_matches('\u{feff}').trim_start();
        if start.starts_with('<')
            || start.starts_with("%PDF-")
            || start.starts_with("%!PS")
            || !text.contains('\\')
        {
            return Err(io::Error::other("不是可读的 TeX 源码"));
        }
        fs::write(staging.path().join("main.tex"), bytes)?;
        BTreeMap::from([("main.tex".into(), text)])
    };
    if stream.limit() == 0 || texts.is_empty() {
        return Err(io::Error::other("解压后超过 128 MiB 或未找到 TeX 源码"));
    }
    fs::rename(staging.path(), dest)?;
    Ok(texts)
}

fn extract_tar(input: impl Read, root: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut texts = BTreeMap::new();
    let mut remaining_text = MAX_TEXT;
    let mut archive = tar::Archive::new(input);
    for (i, entry) in archive.entries()?.enumerate() {
        if i >= MAX_ENTRIES {
            return Err(io::Error::other("源码包条目过多"));
        }
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let name = safe_name(&entry.path_bytes())?;
        let path = root.join(&name);
        if kind.is_dir() {
            fs::create_dir_all(path)?;
            continue;
        }
        if !kind.is_file() || name.is_empty() {
            return Err(io::Error::other("源码包中含链接、特殊文件或空文件名"));
        }
        let size = entry.size();
        if size > MAX_FILE {
            return Err(io::Error::other("单个文件超过 64 MiB"));
        }
        fs::create_dir_all(path.parent().unwrap())?;
        // 禁止同名条目覆盖（含大小写不敏感文件系统上的别名）。
        let mut output = File::create_new(&path)?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let written = match ext.to_ascii_lowercase().as_str() {
            "tex" | "ltx" | "latex" | "sty" | "cls" | "bib" | "bbl" | "def" | "clo" => {
                remaining_text = remaining_text
                    .checked_sub(size)
                    .ok_or_else(|| io::Error::other("源码文本合计超过 16 MiB"))?;
                let mut bytes = Vec::with_capacity(size as usize);
                entry.read_to_end(&mut bytes)?;
                texts.insert(name, source_text(&bytes)?);
                output.write_all(&bytes)?;
                bytes.len() as u64
            }
            _ => io::copy(&mut entry, &mut output)?,
        };
        if written != size {
            return Err(io::Error::other("源码包文件被截断"));
        }
    }
    Ok(texts)
}

fn source_text(bytes: &[u8]) -> io::Result<String> {
    if bytes.contains(&0) {
        return Err(io::Error::other("源码包含二进制数据"));
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn safe_name(bytes: &[u8]) -> io::Result<String> {
    let raw = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    if raw.len() > 1024
        || raw.starts_with('/')
        || raw.contains(['\\', ':'])
        || raw.chars().any(char::is_control)
    {
        return Err(io::Error::other("无效的源码包路径"));
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.ends_with(['.', ' ']) || parts.len() >= 32 {
            return Err(io::Error::other("源码包路径越界或过深"));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use tar::{Builder, EntryType, Header};

    const TEX: &[u8] = b"\\documentclass{article}\n\\input{sections/part}\n";

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn archive(extra: &str, kind: EntryType, content: &[u8]) -> Vec<u8> {
        let mut builder = Builder::new(Vec::new());
        for (name, kind, data) in [
            ("./paper.tex", EntryType::Regular, TEX),
            ("sections/part.TEX", EntryType::Regular, &b"part"[..]),
            (extra, kind, content),
        ] {
            let mut header = Header::new_gnu();
            // 直接写入原始名称，覆盖正常打包工具会提前拒绝的路径。
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder.append(&header, data).unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn unpack_plain_and_gzip_to_main_tex() {
        for bytes in [TEX.to_vec(), gzip(TEX)] {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("source");
            let dest = root.path().join("files");
            fs::write(&src, bytes).unwrap();
            let texts = unpack(&src, &dest).unwrap();
            assert_eq!(texts["main.tex"].as_bytes(), TEX);
            assert_eq!(fs::read(dest.join("main.tex")).unwrap(), TEX);
        }
    }

    #[test]
    fn unpack_tar_and_tar_gz_preserves_binary_assets() {
        let img = b"\x89PNG\0\xff";
        let tar = archive("fig/a.png", EntryType::Regular, img);
        for bytes in [gzip(&tar), tar] {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("source");
            let dest = root.path().join("files");
            fs::create_dir(&dest).unwrap();
            fs::write(&src, bytes).unwrap();
            let texts = unpack(&src, &dest).unwrap();
            assert_eq!(texts.len(), 2);
            assert_eq!(texts["paper.tex"].as_bytes(), TEX);
            assert_eq!(texts["sections/part.TEX"], "part");
            assert_eq!(fs::read(dest.join("fig/a.png")).unwrap(), img);
        }
    }

    #[test]
    fn unpack_rejects_unsafe_entries_without_publishing_partial_files() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dest = root.path().join("files");
        for (name, kind) in [
            ("../escape", EntryType::Regular),
            ("a/../../escape", EntryType::Regular),
            ("/absolute.tex", EntryType::Regular),
            ("C:\\escape", EntryType::Regular),
            ("paper.tex", EntryType::Regular),
            ("link", EntryType::Symlink),
            ("link", EntryType::Link),
            ("pipe", EntryType::Fifo),
        ] {
            fs::write(&src, archive(name, kind, b"")).unwrap();
            assert!(unpack(&src, &dest).is_err(), "{name}");
            assert!(!dest.exists());
            assert!(!root.path().join("escape").exists());
        }
    }

    #[test]
    fn unpack_rejects_non_tex_responses_and_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dest = root.path().join("files");
        for content in [
            " <html>\\error",
            "%PDF-1.4\\data",
            "%!PS\\data",
            "not found",
        ] {
            fs::write(&src, content).unwrap();
            assert!(unpack(&src, &dest).is_err());
        }
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("main.tex"), "old").unwrap();
        fs::write(&src, TEX).unwrap();
        assert!(unpack(&src, &dest).is_err());
        assert_eq!(fs::read_to_string(dest.join("main.tex")).unwrap(), "old");
    }

    #[test]
    fn unpack_rejects_corrupt_gzip_and_oversized_text() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dest = root.path().join("files");
        let mut corrupt = gzip(&archive("a.tex", EntryType::Regular, TEX));
        corrupt.pop();
        fs::write(&src, corrupt).unwrap();
        assert!(unpack(&src, &dest).is_err());
        let mut enc = GzEncoder::new(File::create(&src).unwrap(), Compression::fast());
        enc.write_all(TEX).unwrap();
        io::copy(&mut io::repeat(b'a').take(MAX_TEXT), &mut enc).unwrap();
        enc.finish().unwrap();
        assert!(unpack(&src, &dest).unwrap_err().contains("16 MiB"));
        assert!(!dest.exists());
    }
}
