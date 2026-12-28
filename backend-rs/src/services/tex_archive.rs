//! 将 arXiv 的 tar、gzip 或单文件源码流式转成统一 ZIP，不创建解压目录。
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

use flate2::read::MultiGzDecoder;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

const MIB: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 128 * MIB;
const MAX_FILE: u64 = 64 * MIB;
const MAX_TEXT: u64 = 16 * MIB;
const MAX_ENTRIES: usize = 4096;

fn options() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

/// 完整校验后才发布 ZIP。原始字节直接写入，编码转换只用于清洗。
pub fn convert(source: &Path, dest: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    let file = File::open(source)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_ARCHIVE {
        anyhow::bail!("源码包不是普通文件或超过 128 MiB");
    }
    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::other("无效目标目录"))?;
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    let mut writer = ZipWriter::new(staging.as_file_mut());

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
    if is_tar {
        copy_tar(&mut data, &mut writer)?;
        // tar 遇到结束块即停止，仍要读完以校验 gzip 校验和及总大小。
        io::copy(&mut data, &mut io::sink())?;
    } else {
        let mut bytes = Vec::new();
        data.take(MAX_TEXT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_TEXT {
            anyhow::bail!("源码文本超过 16 MiB");
        }
        let text = source_text(&bytes)?;
        // arXiv 也可能返回 PDF、PostScript 或含脚本的 HTML 错误页。
        let start = text.trim_start_matches('\u{feff}').trim_start();
        if start.starts_with('<')
            || start.starts_with("%PDF-")
            || start.starts_with("%!PS")
            || !text.contains('\\')
        {
            anyhow::bail!("不是可读的 TeX 源码");
        }
        writer.start_file("main.tex", options())?;
        writer.write_all(&bytes)?;
    }
    anyhow::ensure!(stream.limit() > 0, "解压后超过 128 MiB");
    writer.finish()?;
    let texts = read_texts(staging.path(), true)?;
    staging.persist_noclobber(dest)?;
    Ok(texts)
}

fn copy_tar(input: impl Read, writer: &mut ZipWriter<&mut File>) -> anyhow::Result<()> {
    let mut archive = tar::Archive::new(input);
    for (i, entry) in archive.entries()?.enumerate() {
        anyhow::ensure!(i < MAX_ENTRIES, "源码包条目过多");
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let name = safe_name(&entry.path_bytes())?;
        if kind.is_dir() {
            if !name.is_empty() {
                writer.add_directory(name, options())?;
            }
            continue;
        }
        anyhow::ensure!(
            kind.is_file() && !name.is_empty(),
            "源码包中含链接、特殊文件或空文件名"
        );
        let size = entry.size();
        anyhow::ensure!(size <= MAX_FILE, "单个文件超过 64 MiB");
        // ZipWriter 会拒绝归一化后的重名条目。
        writer.start_file(name, options())?;
        anyhow::ensure!(io::copy(&mut entry, writer)? == size, "源码包文件被截断");
    }
    Ok(())
}

/// 首次转换读完每个条目以校验 CRC；本地重建已核对整包 SHA256，只解压文本。
pub fn read_texts(path: &Path, verify_assets: bool) -> anyhow::Result<BTreeMap<String, String>> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
    anyhow::ensure!(zip.len() <= MAX_ENTRIES, "源码包条目过多");
    let mut texts = BTreeMap::new();
    let mut remaining_text = MAX_TEXT;
    let mut remaining = MAX_ARCHIVE;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = safe_name(entry.name_raw())?;
        if entry.is_dir() {
            continue;
        }
        let size = entry.size();
        anyhow::ensure!(size <= MAX_FILE && size <= remaining, "ZIP 解压大小超限");
        remaining -= size;
        let ext = Path::new(&name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let mut limited = (&mut entry).take(size + 1);
        match ext.to_ascii_lowercase().as_str() {
            "tex" | "ltx" | "latex" | "sty" | "cls" | "bib" | "bbl" | "def" | "clo" => {
                remaining_text = remaining_text
                    .checked_sub(size)
                    .ok_or_else(|| io::Error::other("源码文本合计超过 16 MiB"))?;
                let mut bytes = Vec::with_capacity(size as usize);
                anyhow::ensure!(
                    limited.read_to_end(&mut bytes)? as u64 == size,
                    "ZIP 文本长度错误"
                );
                texts.insert(name, source_text(&bytes)?);
            }
            _ if verify_assets => {
                anyhow::ensure!(
                    io::copy(&mut limited, &mut io::sink())? == size,
                    "ZIP 资源长度错误"
                );
            }
            _ => {}
        }
    }
    anyhow::ensure!(!texts.is_empty(), "未找到 TeX 源码");
    Ok(texts)
}

/// 通过中央目录定位指定条目，调用方在 ZIP 关闭前完成分页或搜索。
pub fn with_text<T>(
    file: File,
    name: &str,
    read: impl FnOnce(&mut dyn Read) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut zip = ZipArchive::new(BufReader::new(file))?;
    let entry = zip.by_name(name)?;
    let size = entry.size();
    anyhow::ensure!(size <= MAX_TEXT, "ZIP 文本过大");
    let mut limited = entry.take(size + 1);
    let result = read(&mut limited)?;
    anyhow::ensure!(limited.limit() == 1, "ZIP 文本长度错误");
    Ok(result)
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
    use std::fs;

    fn contents(path: &Path, name: &str) -> Vec<u8> {
        let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut data = Vec::new();
        zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
        data
    }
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
    fn convert_plain_and_gzip_to_main_tex() {
        for bytes in [TEX.to_vec(), gzip(TEX)] {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("source");
            let dest = root.path().join("source.zip");
            fs::write(&src, bytes).unwrap();
            let texts = convert(&src, &dest).unwrap();
            assert_eq!(texts["main.tex"].as_bytes(), TEX);
            assert_eq!(contents(&dest, "main.tex"), TEX);
        }
    }

    #[test]
    fn convert_tar_and_tar_gz_preserves_binary_assets() {
        let img = b"\x89PNG\0\xff";
        let tar = archive("fig/a.png", EntryType::Regular, img);
        for bytes in [gzip(&tar), tar] {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("source");
            let dest = root.path().join("source.zip");
            fs::write(&src, bytes).unwrap();
            let texts = convert(&src, &dest).unwrap();
            assert_eq!(texts.len(), 2);
            assert_eq!(texts["paper.tex"].as_bytes(), TEX);
            assert_eq!(texts["sections/part.TEX"], "part");
            assert_eq!(contents(&dest, "fig/a.png"), img);
        }
    }

    #[test]
    fn convert_rejects_unsafe_entries_without_publishing_partial_files() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dest = root.path().join("source.zip");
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
            assert!(convert(&src, &dest).is_err(), "{name}");
            assert!(!dest.exists());
            assert!(!root.path().join("escape").exists());
        }
    }

    #[test]
    fn convert_rejects_non_tex_responses_and_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dest = root.path().join("source.zip");
        for content in [
            " <html>\\error",
            "%PDF-1.4\\data",
            "%!PS\\data",
            "not found",
        ] {
            fs::write(&src, content).unwrap();
            assert!(convert(&src, &dest).is_err());
        }
        fs::write(&dest, "old").unwrap();
        fs::write(&src, TEX).unwrap();
        assert!(convert(&src, &dest).is_err());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "old");
    }

    #[test]
    fn convert_rejects_corrupt_gzip_and_oversized_text() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dest = root.path().join("source.zip");
        let mut corrupt = gzip(&archive("a.tex", EntryType::Regular, TEX));
        corrupt.pop();
        fs::write(&src, corrupt).unwrap();
        assert!(convert(&src, &dest).is_err());
        let mut enc = GzEncoder::new(File::create(&src).unwrap(), Compression::fast());
        enc.write_all(TEX).unwrap();
        io::copy(&mut io::repeat(b'a').take(MAX_TEXT), &mut enc).unwrap();
        enc.finish().unwrap();
        assert!(convert(&src, &dest)
            .unwrap_err()
            .to_string()
            .contains("16 MiB"));
        assert!(!dest.exists());
    }
}
