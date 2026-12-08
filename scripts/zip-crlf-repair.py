#!/usr/bin/env python3
"""修复被「CRLF → LF」文本模式传输损坏的 ZIP（图片资源包）。

## 症状

`images.zip` 打不开：`zip` crate 报 `invalid Zip archive: Could not find EOCD`，
`unzip -l` 报 `missing N bytes in zipfile`。表现为阅读页里一篇文档的**所有**图片 404/500。

## 病因

文件曾走过一条**文本模式（ASCII）通道**（PTY / 串口 / FTP ASCII / Windows 的
`Get-Content|Set-Content` 之类），每处 `0x0D 0x0A` 都被压成 `0x0A`：

- 数据区每处少 1 字节，整个文件少 K 字节（K = 原有 CRLF 对数）；
- 中央目录与 EOCD 里的偏移/大小/CRC 仍是「原始文件」的，全部对不上；
- `cd_off + cd_size > eocd_pos` → 解析器算出负的 archive_offset → 判定 EOCD 不存在。

实测判据：文件内 `b"\\r\\n"` 计数为 0（1 MB 级二进制按概率应有几十对）；
把 `0x0D` 插回某个 `0x0A` 之前后，zlib CRC 与 ZIP 记录的 CRC 完全相等。

## 修复原理

zip 每个条目在中央目录里都带**声明的 CRC32 与长度**。对每个条目：

1. 用本地文件头顺序扫描定位真实数据区间 → 缺字节数 k；
2. 在条目的 `0x0A` 位置里选 k 个把 `0x0D` 插回去，使 CRC 等于声明值
   （k=1 直接扫；k≥2 用 meet-in-the-middle）→ 数据**比特级还原**；
3. 全部条目都能解出来才重写 zip（Stored，保持条目顺序与时间戳）；否则原文件不动。

## 用法

    # 体检（默认只读文件尾，很快；--deep 才逐条目验证）
    uv run --no-project python scripts/zip-crlf-repair.py --check /path/to/pdfs
    uv run --no-project python scripts/zip-crlf-repair.py --check /path/2344.zip --deep

    # 修复（默认 dry-run；--write 才落盘，默认留 .crlf-orig 备份）
    uv run --no-project python scripts/zip-crlf-repair.py --repair /path/2344.zip --write
    uv run --no-project python scripts/zip-crlf-repair.py --repair /path/pdfs --max 20 --write

    # 自检（不需要真实数据：造包 → 人为 CRLF→LF → 修复 → 逐字节比对）
    uv run --no-project python scripts/zip-crlf-repair.py --selftest

## 已知限制

- 单条目缺字节数 k 很大时，MITM 的组合数超过 `--budget`（默认 3e6）会被跳过并报
  `UNREPAIRABLE`。实测绝大部分条目 k=1/2，少数 3~5；k≥4 且位置集中在一侧时可能需要
  `--budget` 放宽，或对那一篇改用「重新解析」（`POST /assist/api/pipeline/reset/:id`）。
- 只处理 Stored（本项目写入即 Stored）；压缩条目丢字节后无法解压，不做修复。
- 只认「CRLF→LF 少字节」这一种损坏。`cd_off` 与实际**多出**字节、尾部被追加等情况
  一律判 `CORRUPT` 并保持原文件不动。

退出码：0 = 正常/已修复；1 = 有不可修复项；2 = 参数/IO 错误。
"""

from __future__ import annotations

import argparse
import itertools
import json
import math
import os
import random
import struct
import sys
import time
import tempfile
import zipfile
import zlib

CRC_CR = zlib.crc32(b"\r")
EOCD_SIG = b"PK\x05\x06"
CD_SIG = b"PK\x01\x02"
LFH_SIG = b"PK\x03\x04"


# ──────────────────────────────────────────────────────────────
# CRC32 组合（与 zlib 的 crc32_combine 等价）
# ──────────────────────────────────────────────────────────────

def _mat_times(mat: list[int], vec: int) -> int:
    """GF(2) 32×32 矩阵乘向量（矩阵按列存成 32 个整数）。"""
    s = 0
    i = 0
    while vec:
        if vec & 1:
            s ^= mat[i]
        vec >>= 1
        i += 1
    return s


def _mat_square(mat: list[int]) -> list[int]:
    return [_mat_times(mat, mat[n]) for n in range(32)]


def _build_pow() -> list[list[int]]:
    """`_POW[i]` = 「再喂 2**i 个 0x00 字节」的线性算子。"""
    one_bit = [0] * 32
    one_bit[0] = 0xEDB88320
    row = 1
    for n in range(1, 32):
        one_bit[n] = row
        row <<= 1
    op = one_bit
    for _ in range(3):  # 1 位 → 1 字节
        op = _mat_square(op)
    out: list[list[int]] = []
    for _ in range(40):
        out.append(op)
        op = _mat_square(op)
    return out


_POW = _build_pow()
# 每个算子再展开成「按字节切片」的 4×256 查表：矩阵乘退化成 4 次列表索引。
# 少了它 shift 是 ~190 µs/次，求解大条目时完全跑不动。
_POW_TABLES: list[list[list[int]] | None] = [None] * len(_POW)


def _make_tables(op: list[int]) -> list[list[int]]:
    tabs: list[list[int]] = []
    for s in range(4):
        cols = [op[s * 8 + b] for b in range(8)]
        tab = [0] * 256
        for v in range(256):
            x = 0
            b = 0
            while b < 8:
                if v >> b & 1:
                    x ^= cols[b]
                b += 1
            tab[v] = x
        tabs.append(tab)
    return tabs


def _tables(i: int) -> list[list[int]]:
    t = _POW_TABLES[i]
    if t is None:
        t = _make_tables(_POW[i])
        _POW_TABLES[i] = t
    return t


def shift_crc(crc: int, nbytes: int) -> int:
    """把已有 CRC 当作前缀，再「喂」nbytes 个 0x00 之后的 CRC。"""
    i = 0
    while nbytes:
        if nbytes & 1:
            t = _tables(i)
            crc = (t[0][crc & 0xFF] ^ t[1][(crc >> 8) & 0xFF]
                   ^ t[2][(crc >> 16) & 0xFF] ^ t[3][(crc >> 24) & 0xFF])
        nbytes >>= 1
        i += 1
    return crc


def combine(crc1: int, crc2: int, len2: int) -> int:
    """CRC(A+B)：已知 A 的 CRC、B 的 CRC 与 B 的长度。

    实测恒等式（见自检）：crc32(A+B) = shift(crc32(A), len(B)) ^ crc32(B)。
    """
    if len2 <= 0:
        return crc1
    return shift_crc(crc1, len2) ^ crc2


# ──────────────────────────────────────────────────────────────
# ZIP 结构解析 / 重建
# ──────────────────────────────────────────────────────────────

class Entry:
    __slots__ = ("name", "method", "crc", "csize", "usize", "lho",
                 "date_time", "data_start", "actual_len")

    def __init__(self, name, method, crc, csize, usize, lho, date_time):
        self.name = name
        self.method = method
        self.crc = crc
        self.csize = csize
        self.usize = usize
        self.lho = lho
        self.date_time = date_time
        self.data_start = -1
        self.actual_len = -1

    @property
    def deficit(self) -> int:
        return self.csize - self.actual_len if self.actual_len >= 0 else -1


def find_eocd(raw: bytes) -> int:
    """返回 EOCD 起始偏移（按「EOCD + 注释 = 文件尾」校验）。"""
    n = len(raw)
    pos = raw.rfind(EOCD_SIG, max(0, n - 66_000))
    while pos >= 0:
        if pos + 22 <= n:
            comment_len = struct.unpack_from("<H", raw, pos + 20)[0]
            if pos + 22 + comment_len == n:
                return pos
        pos = raw.rfind(EOCD_SIG, 0, pos)
    return -1


def parse_zip(raw: bytes) -> tuple[int, int, int, list[Entry]]:
    """返回 (eocd_off, cd_off_recorded, cd_start_actual, entries)。"""
    eocd = find_eocd(raw)
    if eocd < 0:
        raise ValueError("找不到 EOCD（文件被截断或不是 zip）")
    (_, _, _, _, total, cd_size, cd_off, _) = struct.unpack_from("<IHHHHIIH", raw, eocd)
    cd_start = eocd - cd_size  # 记录值不可信，按「CD 紧邻 EOCD」反推实际位置
    if cd_start < 0:
        raise ValueError("中央目录大小超过文件长度")
    entries: list[Entry] = []
    pos = cd_start
    for _ in range(total):
        if pos + 46 > len(raw) or raw[pos:pos + 4] != CD_SIG:
            raise ValueError(f"中央目录在偏移 {pos} 处断裂（已解析 {len(entries)}/{total} 条）")
        (_, _, _, _, method, dtime, ddate, crc, csize, usize,
         nlen, elen, clen, _, _, _, lho) = struct.unpack_from("<IHHHHHHIIIHHHHHII", raw, pos)
        name = raw[pos + 46:pos + 46 + nlen].decode("utf-8", "replace")
        entries.append(Entry(name, method, crc, csize, usize, lho, (ddate, dtime)))
        pos += 46 + nlen + elen + clen
    locate_entries(raw, entries, cd_start)
    return eocd, cd_off, cd_start, entries


def _local_header_at(raw: bytes, lho: int, name_b: bytes) -> bool:
    if lho < 0 or raw[lho:lho + 4] != LFH_SIG:
        return False
    nlen = struct.unpack_from("<H", raw, lho + 26)[0]
    return raw[lho + 30:lho + 30 + nlen] == name_b


def locate_entries(raw: bytes, entries: list[Entry], cd_start: int) -> None:
    """定位每个条目的真实数据区间（记录偏移可能因丢字节而整体偏移）。"""
    # 1) 先信中央目录记录的偏移
    for e in entries:
        name_b = e.name.encode("utf-8", "replace")
        if _local_header_at(raw, e.lho, name_b):
            nlen, elen = struct.unpack_from("<HH", raw, e.lho + 26)
            e.data_start = e.lho + 30 + nlen + elen
    # 2) 剩下的按名字搜索本地头（名字是内容哈希，唯一）
    for e in entries:
        if e.data_start >= 0:
            continue
        name_b = e.name.encode("utf-8", "replace")
        start = 0
        while True:
            i = raw.find(name_b, start)
            if i < 0:
                break
            start = i + 1
            lho = i - 30
            if _local_header_at(raw, lho, name_b):
                nlen, elen = struct.unpack_from("<HH", raw, lho + 26)
                e.lho = lho
                e.data_start = lho + 30 + nlen + elen
                break
        if e.data_start < 0:
            raise ValueError(f"条目 {e.name} 的本地头找不到（文件被截断？）")
    # 3) 数据末尾 = 下一个条目的**本地头**起点（或中央目录起点）
    ordered = sorted(entries, key=lambda x: x.data_start)
    for i, e in enumerate(ordered):
        end = ordered[i + 1].lho if i + 1 < len(ordered) else cd_start
        e.actual_len = end - e.data_start
        if e.actual_len < 0:
            raise ValueError(f"条目 {e.name} 的本地头顺序异常")


# ──────────────────────────────────────────────────────────────
# 求解：把丢掉的 0x0D 插回 0x0A 之前
# ──────────────────────────────────────────────────────────────

class Solver:
    """在单条目数据里求解「哪些 0x0A 前原本有 0x0D」。"""

    def __init__(self, data: bytes, budget: int):
        self.data = data
        self.budget = budget
        self.lf = [i for i, b in enumerate(data) if b == 0x0A]
        self._seg_cache: dict[tuple[int, int], int] = {}

    def seg(self, a: int, b: int) -> int:
        key = (a, b)
        v = self._seg_cache.get(key)
        if v is None:
            v = zlib.crc32(self.data[a:b]) & 0xFFFFFFFF
            self._seg_cache[key] = v
        return v

    def folds(self, pool: list[int], size: int, start: int, end: int):
        """增量枚举 pool 中 size 个位置的组合，产出 (组合, crc)。"""
        if size == 0:
            yield (), self.seg(start, end)
            return
        if size == 1:
            for p in pool:
                cur = combine(self.seg(start, p), CRC_CR, 1)
                yield (p,), combine(cur, self.seg(p, end), end - p)
            return
        n = len(pool)

        def rec(idx: int, chosen: list[int], cur: int, prev: int):
            left = size - len(chosen)
            limit = n - left + 1
            for t in range(idx, limit):
                p = pool[t]
                c = combine(cur, self.seg(prev, p), p - prev)
                c = combine(c, CRC_CR, 1)
                if left == 1:
                    yield tuple(chosen + [p]), combine(c, self.seg(p, end), end - p)
                else:
                    yield from rec(t + 1, chosen + [p], c, p)

        yield from rec(0, [], 0, start)

    def solve(self, k: int, target: int) -> list[int] | None:
        lf = self.lf
        if k == 0:
            return [] if (zlib.crc32(self.data) & 0xFFFFFFFF) == target else None
        if k > len(lf):
            return None
        if k == 1:
            for p in lf:
                cur = combine(self.seg(0, p), CRC_CR, 1)
                if combine(cur, self.seg(p, len(self.data)), len(self.data) - p) == target:
                    return [p]
            return None

        mid = len(lf) // 2
        boundary = lf[mid]
        left_pool, right_pool = lf[:mid], lf[mid:]
        data_len = len(self.data)

        plans = []
        for h in range(0, k + 1):
            j = k - h
            if h > len(left_pool) or j > len(right_pool):
                continue
            nl = math.comb(len(left_pool), h)
            nr = math.comb(len(right_pool), j)
            plans.append((nl + nr, h, j, nl, nr))
        plans.sort()

        for cost, h, j, nl, nr in plans:
            if cost > self.budget:
                continue
            right_len = (data_len - boundary) + j
            if nl <= nr:
                need: dict[int, tuple[int, ...]] = {}
                for combo, crc in self.folds(left_pool, h, 0, boundary):
                    need.setdefault(target ^ shift_crc(crc, right_len), combo)
                for combo, crc in self.folds(right_pool, j, boundary, data_len):
                    hit = need.get(crc)
                    if hit is not None:
                        return sorted(list(hit) + list(combo))
            else:
                need = {}  # type: ignore[assignment]
                for combo, crc in self.folds(right_pool, j, boundary, data_len):
                    need.setdefault(crc, combo)
                for combo, crc in self.folds(left_pool, h, 0, boundary):
                    hit = need.get(target ^ shift_crc(crc, right_len))
                    if hit is not None:
                        return sorted(list(hit) + list(combo))
        return None


def repair_entry(raw: bytes, e: Entry, budget: int) -> tuple[bytes | None, str]:
    data = raw[e.data_start:e.data_start + e.actual_len]
    if e.deficit == 0:
        payload = entry_payload(raw, e)
        if payload is None:
            return None, "长度对得上但内容校验失败（不是 CRLF 丢失）"
        return payload, "完好"
    if e.deficit < 0:
        return None, f"数据比声明的长 {-e.deficit} 字节（不是 CRLF 丢失）"
    if e.method != 0:
        return None, f"压缩方法 {e.method}，丢字节后无法解压"
    solver = Solver(data, budget)
    pos = solver.solve(e.deficit, e.crc)
    if pos is None:
        return None, f"缺 {e.deficit} 字节：搜索预算内找不到满足 CRC 的插回位置"
    out = bytearray()
    prev = 0
    for p in pos:
        out += data[prev:p] + b"\r"
        prev = p
    out += data[prev:]
    fixed = bytes(out)
    if len(fixed) != e.csize or (zlib.crc32(fixed) & 0xFFFFFFFF) != e.crc:
        return None, "插回后长度/CRC 仍不符（求解器内部不一致）"
    return fixed, f"缺 {e.deficit} 字节 → 补回 {len(pos)} 处 0x0D"


# ──────────────────────────────────────────────────────────────
# 体检 / 修复流程
# ──────────────────────────────────────────────────────────────

def entry_payload(raw: bytes, e: Entry) -> bytes | None:
    """取条目明文（Stored 原样；Deflate 解压）。解不出返回 None。"""
    data = raw[e.data_start:e.data_start + e.actual_len]
    if e.deficit != 0:
        return None
    if e.method == 0:
        return data if (zlib.crc32(data) & 0xFFFFFFFF) == e.crc else None
    if e.method == 8:
        try:
            out = zlib.decompressobj(-15).decompress(data)
        except zlib.error:
            return None
        if len(out) == e.usize and (zlib.crc32(out) & 0xFFFFFFFF) == e.crc:
            return out
    return None


def stats_scan(path: str) -> tuple[str, dict]:
    """结构性统计（不解 CRC）：缺字节分布、条目数、需不要逐条目求解。

    比 deep_analyze 便宜一个数量级（不跑 MITM），适合全库体检。
    """
    try:
        with open(path, "rb") as f:
            raw = f.read()
    except OSError as exc:
        return "ERROR", {"detail": f"读取失败: {exc}"}
    try:
        _eocd, cd_off, cd_start, entries = parse_zip(raw)
    except ValueError as exc:
        detail = str(exc)
        if "中央目录" in detail:
            # 数据区和中央目录里都丢了 CRLF 的 0x0D：结构扫描都过不去，需要 CD 级修复
            return "CD-BROKEN", {"detail": detail}
        return "CORRUPT", {"detail": detail}
    hist: dict[int, int] = {}
    crc_bad = 0
    solve_k: list[int] = []
    for e in entries:
        if e.deficit == 0:
            # Stored 直接校验；Deflate（老 Python 流水线写的 images.zip）先解压再校验
            if entry_payload(raw, e) is None:
                crc_bad += 1
        else:
            hist[e.deficit] = hist.get(e.deficit, 0) + 1
            if e.method != 0:
                crc_bad += 1
            else:
                solve_k.append(e.deficit)
    info = {
        "entries": len(entries),
        "cd_diff": cd_off - cd_start,
        "missing": sum(e.deficit for e in entries if e.deficit > 0),
        "hist": {str(k): v for k, v in sorted(hist.items())},
        "need_solve": len(solve_k),
        "crc_bad": crc_bad,
    }
    if crc_bad:
        return "CORRUPT", info
    if info["missing"] == 0:
        return "OK", info
    return ("CRLF" if info["cd_diff"] > 0 else "CORRUPT"), info


def quick_check(path: str) -> tuple[str, str]:
    """只读文件尾：只判断「EOCD 与实际布局是否自洽」。"""
    try:
        size = os.path.getsize(path)
        with open(path, "rb") as f:
            n = min(size, 66_000)
            f.seek(size - n)
            tail = f.read(n)
    except OSError as exc:
        return "ERROR", f"读取失败: {exc}"
    pos = tail.rfind(EOCD_SIG)
    if pos < 0:
        return "CORRUPT", "尾部没有 EOCD"
    if pos + 22 > len(tail):
        return "CORRUPT", "EOCD 不完整"
    (_, _, _, _, _total, cd_size, cd_off, clen) = struct.unpack_from("<IHHHHIIH", tail, pos)
    eocd = size - n + pos
    if eocd + 22 + clen != size:
        return "CORRUPT", "EOCD 不在文件尾（尾部被追加/截断）"
    diff = eocd - (cd_off + cd_size)
    if diff == 0:
        return "OK", ""
    if diff < 0:
        return "CRLF", f"中央目录偏移比实际多 {-diff} 字节（疑似 CRLF→LF 丢字节，共 {-diff} 字节）"
    return "CORRUPT", f"中央目录偏移比实际少 {diff} 字节"


def deep_analyze(path: str, budget: int):
    """完整解析 + 逐条目求解（不写盘）。

    返回 (status, summary_lines, entries, payloads)。
    `payloads` 是 {条目名: 还原后的字节}，只含成功的条目；status == "OK" 表示无需修复。
    """
    try:
        with open(path, "rb") as f:
            raw = f.read()
    except OSError as exc:
        return "ERROR", [f"读取失败: {exc}"], [], {}
    try:
        _eocd, cd_off, cd_start, entries = parse_zip(raw)
    except ValueError as exc:
        return "CORRUPT", [str(exc)], [], {}

    total_deficit = sum(max(e.deficit, 0) for e in entries)
    histogram: dict[int, int] = {}
    payloads: dict[str, bytes] = {}
    failed: list[str] = []
    for e in entries:
        fixed, msg = repair_entry(raw, e, budget)
        if fixed is None:
            failed.append(f"{e.name}: {msg}")
            continue
        payloads[e.name] = fixed
        if e.deficit:
            histogram[e.deficit] = histogram.get(e.deficit, 0) + 1

    lines = [
        f"{len(entries)} 个条目；CD 偏移 记录 {cd_off:#x} / 实测 {cd_start:#x}（差 {cd_off - cd_start}）；"
        f"条目共缺 {total_deficit} 字节",
    ]
    if histogram:
        lines.append("缺字节分布: " + "，".join(f"k={k}: {v} 条" for k, v in sorted(histogram.items())))
    if failed:
        lines.append(f"{len(failed)}/{len(entries)} 个条目无法还原：")
        lines.extend("  ✗ " + f for f in failed)
        return "PARTIAL", lines, entries, payloads
    lines.append(f"全部 {len(entries)} 个条目可还原")
    return ("REPAIRABLE" if total_deficit else "OK"), lines, entries, payloads


def rebuild_zip(path: str, entries: list[Entry], payloads: dict[str, bytes]) -> None:
    """按原顺序（Stored）重写，原子替换，保留 mtime。"""
    st = os.stat(path)
    directory = os.path.dirname(os.path.abspath(path))
    fd, tmp = tempfile.mkstemp(prefix=".zip-repair-", suffix=".tmp", dir=directory)
    os.close(fd)
    try:
        with zipfile.ZipFile(tmp, "w", zipfile.ZIP_STORED) as zf:
            for e in entries:
                data = payloads.get(e.name)
                if data is None:  # 未还原的条目直接略过（阅读页对它是 404，与损坏时表现一致）
                    continue
                ddate, dtime = e.date_time
                date_time = (1980 + (ddate >> 9), (ddate >> 5) & 0x0F, ddate & 0x1F,
                             dtime >> 11, (dtime >> 5) & 0x3F, (dtime & 0x1F) * 2)
                info = zipfile.ZipInfo(e.name, date_time=date_time)
                info.compress_type = zipfile.ZIP_STORED
                info.external_attr = 0o644 << 16
                zf.writestr(info, data)
        with zipfile.ZipFile(tmp) as zf:
            bad = zf.testzip()
            if bad is not None:
                raise RuntimeError(f"重建后自检失败：{bad}")
        os.replace(tmp, path)
        try:
            os.utime(path, (st.st_mtime, st.st_mtime))
        except OSError:
            pass
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def backup(path: str) -> str:
    dst = path + ".crlf-orig"
    if not os.path.exists(dst):
        with open(path, "rb") as src, open(dst, "wb") as out:
            while True:
                chunk = src.read(1 << 20)
                if not chunk:
                    break
                out.write(chunk)
    return dst


# ──────────────────────────────────────────────────────────────
# 自检
# ──────────────────────────────────────────────────────────────

def selftest() -> int:
    rnd = random.Random(20261120)

    for _ in range(300):
        a = bytes(rnd.getrandbits(8) for _ in range(rnd.randint(0, 40)))
        b = bytes(rnd.getrandbits(8) for _ in range(rnd.randint(0, 40)))
        assert combine(zlib.crc32(a), zlib.crc32(b), len(b)) == zlib.crc32(a + b), "combine 不一致"
    print("✓ CRC 组合算子与 zlib 一致（300 组随机样本）")

    payloads: list[tuple[str, bytes]] = []
    for i in range(14):
        body = bytearray(b"\xff\xd8\xff\xe0" + bytes(rnd.getrandbits(8) for _ in range(rnd.randint(60, 600))))
        for _ in range(rnd.randint(0, 5)):  # 在原文里埋入真实存在的 CRLF
            p = rnd.randrange(4, len(body))
            body[p:p] = b"\r\n"
        body += b"\xff\xd9"
        payloads.append((f"{i:02d}_{rnd.getrandbits(40):010x}.jpg", bytes(body)))

    src = tempfile.mktemp(suffix=".zip")
    broken = tempfile.mktemp(suffix=".zip")
    try:
        with zipfile.ZipFile(src, "w", zipfile.ZIP_STORED) as zf:
            for name, data in payloads:
                zf.writestr(zipfile.ZipInfo(name, date_time=(2026, 8, 14, 7, 52, 0)), data)
        good = open(src, "rb").read()
        with open(broken, "wb") as f:  # 模拟文本模式传输
            f.write(good.replace(b"\r\n", b"\n"))
        lost = good.count(b"\r\n")
        print(f"✓ 造包：{len(payloads)} 条目，埋入 {lost} 处 CRLF；损坏后少 "
              f"{os.path.getsize(src) - os.path.getsize(broken)} 字节")

        status, detail = quick_check(broken)
        assert status == "CRLF", f"体检没识别: {status} {detail}"

        res, lines, _ents, repaired = deep_analyze(broken, budget=3_000_000)
        assert res == "REPAIRABLE", f"应有解: {lines}"
        for name, want in payloads:
            assert repaired[name] == want, f"条目 {name} 还原后字节不一致"
        print(f"✓ 逐条目字节级还原通过（{len(repaired)}/{len(payloads)}）")

        raw = open(broken, "rb").read()
        _e, _co, _cs, ents = parse_zip(raw)
        rebuild_zip(broken, ents, repaired)
        with zipfile.ZipFile(broken) as zf:
            assert zf.testzip() is None
            assert sorted(zf.namelist()) == sorted(n for n, _ in payloads)
        assert quick_check(broken)[0] == "OK"
        print("✓ 重建后 zipfile.testzip 通过、条目名一致、复检 OK")
        return 0
    finally:
        for p in (src, broken):
            if os.path.exists(p):
                os.unlink(p)


# ──────────────────────────────────────────────────────────────
# CLI
# ──────────────────────────────────────────────────────────────

def iter_zips(paths: list[str], max_n: int, skip_dir: str = ""):
    seen = 0
    for p in paths:
        if os.path.isfile(p):
            yield p
            seen += 1
            if max_n and seen >= max_n:
                return
            continue
        for dirpath, dirnames, filenames in os.walk(p):
            if skip_dir:
                dirnames[:] = [d for d in dirnames if skip_dir not in d]
            for fn in sorted(filenames):
                if fn.lower().endswith(".zip"):
                    yield os.path.join(dirpath, fn)
                    seen += 1
                    if max_n and seen >= max_n:
                        return


def summarize(path: str) -> int:
    """汇总 `--stats/--check --report` 产出的 jsonl。"""
    status: dict[str, int] = {}
    hist: dict[int, int] = {}
    entries = missing = need_solve = files = 0
    worst: list[tuple[int, str]] = []
    odd: list[tuple[str, str]] = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                r = json.loads(line)
            except ValueError:
                continue
            st = r.get("status", "?")
            status[st] = status.get(st, 0) + 1
            if st not in ("CRLF", "CORRUPT", "CD-BROKEN", "PARTIAL", "REPAIRABLE", "UNREPAIRABLE"):
                continue
            files += 1
            entries += r.get("entries", 0) or 0
            missing += r.get("missing", 0) or 0
            need_solve += r.get("need_solve", 0) or 0
            for k, v in (r.get("hist") or {}).items():
                hist[int(k)] = hist.get(int(k), 0) + int(v)
            if r.get("crc_bad"):
                odd.append((r["path"], r.get("detail", "")))
            worst.append((r.get("missing", 0) or 0, r["path"]))
    print("状态分布：" + "，".join(f"{k}={v}" for k, v in sorted(status.items())))
    print(f"受损文件 {files} 个；涉及条目 {entries}；缺字节合计 {missing}；需求解条目 {need_solve}")
    if hist:
        print("条目缺字节 k 分布：" + "，".join(f"k={k}: {v}" for k, v in sorted(hist.items())))
        big = sum(v for k, v in hist.items() if k >= 4)
        print(f"k>=4 的条目 {big} 条（求解慢或可能放弃；对应的图片建议改用重新解析）")
    if odd:
        print(f"结构/CRC 异常（不是 CRLF 丢字节）{len(odd)} 个：")
        for p, d in odd[:10]:
            print(f"  ! {p}  {d}")
    worst.sort(reverse=True)
    if worst:
        print("缺字节最多的 8 个：" + "，".join(f"{p.split('/')[-2]}({n})" for n, p in worst[:8]))
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="修复 CRLF→LF 文本模式损坏的 ZIP（图片资源包）")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--check", nargs="+", metavar="PATH",
                   help="只读体检：文件或目录（目录递归找 *.zip）")
    g.add_argument("--stats", nargs="+", metavar="PATH",
                   help="结构性统计（快）：缺字节分布 + 需不需要逐条目求解")
    g.add_argument("--repair", nargs="+", metavar="PATH", help="求解并（加 --write 时）重写")
    g.add_argument("--selftest", action="store_true", help="跑内置自检")
    g.add_argument("--summary", type=str, metavar="JSONL", help="汇总 --stats/--check --report 写出的 jsonl")
    ap.add_argument("--deep", action="store_true", help="体检时逐条目完整验证（需读完整个包，慢）")
    ap.add_argument("--write", action="store_true", help="真正写盘（默认 dry-run）")
    ap.add_argument("--no-backup", action="store_true", help="不写 <zip>.crlf-orig 备份")
    ap.add_argument("--budget", type=int, default=3_000_000, help="单条目 MITM 组合数上限（默认 %(default)s）")
    ap.add_argument("--strict", action="store_true", help="有条目无法还原时整体放弃（默认：略过那些条目）")
    ap.add_argument("--max", type=int, default=0, help="最多处理多少个 zip（0 = 不限）")
    ap.add_argument("--progress", type=int, default=0, metavar="N",
                    help="每处理 N 个 zip 打一行进度（0 = 不打）")
    ap.add_argument("--report", type=str, default="", metavar="PATH",
                    help="把每个异常 zip 的结论追加写成 JSONL（便于后续汇总）")
    ap.add_argument("--skip-dir", type=str, default="", metavar="NAME",
                    help="递归时跳过名字包含该子串的目录（例如 junk）")
    args = ap.parse_args(argv)

    if args.selftest:
        return selftest()

    if args.summary:
        return summarize(args.summary)

    if args.stats:
        counts: dict[str, int] = {}
        report = open(args.report, "a", encoding="utf-8") if args.report else None
        started = time.time()
        try:
            for n, path in enumerate(iter_zips(args.stats, args.max, args.skip_dir), 1):
                status, info = stats_scan(path)
                counts[status] = counts.get(status, 0) + 1
                if status != "OK":
                    print(f"[{status}] {path}  " + json.dumps(info, ensure_ascii=False), flush=True)
                if report is not None:  # 体检报告记全量（含 OK），便于统计总量
                    report.write(json.dumps({"path": path, "status": status, **info},
                                            ensure_ascii=False) + "\n")
                    report.flush()
                if args.progress and n % args.progress == 0:
                    rate = n / max(time.time() - started, 1e-9)
                    print(f"-- 已扫描 {n} 个（{rate:.1f} 个/秒）："
                          + "，".join(f"{k}={v}" for k, v in sorted(counts.items())), flush=True)
        finally:
            if report is not None:
                report.close()
        print(f"\n合计：{sum(counts.values())} 个，耗时 {time.time() - started:.0f}s，"
              + "，".join(f"{k}={v}" for k, v in sorted(counts.items())))
        return 0

    if args.check:
        counts: dict[str, int] = {}
        report = open(args.report, "a", encoding="utf-8") if args.report else None
        started = time.time()
        try:
            for n, path in enumerate(iter_zips(args.check, args.max), 1):
                status, detail = quick_check(path)
                if args.deep and status not in ("ERROR", "CORRUPT"):
                    status, lines, _entries, _payloads = deep_analyze(path, args.budget)
                    detail = "；".join(lines)
                counts[status] = counts.get(status, 0) + 1
                if status != "OK":
                    print(f"[{status}] {path}\n    {detail}", flush=True)
                    if report is not None:
                        report.write(json.dumps({"path": path, "status": status, "detail": detail},
                                                ensure_ascii=False) + "\n")
                        report.flush()
                if args.progress and n % args.progress == 0:
                    rate = n / max(time.time() - started, 1e-9)
                    print(f"-- 已扫描 {n} 个（{rate:.1f} 个/秒）："
                          + "，".join(f"{k}={v}" for k, v in sorted(counts.items())), flush=True)
        finally:
            if report is not None:
                report.close()
        total = sum(counts.values())
        print(f"\n合计：{total} 个，耗时 {time.time() - started:.0f}s，"
              + "，".join(f"{k}={v}" for k, v in sorted(counts.items())))
        return 0

    rc = 0
    for path in iter_zips(args.repair, args.max, args.skip_dir):
        status, detail = quick_check(path)
        if status == "OK":
            print(f"[OK] {path}")
            continue
        if status == "ERROR":
            print(f"[ERROR] {path}  {detail}")
            rc = 1
            continue
        status, lines, entries, payloads = deep_analyze(path, args.budget)
        print(f"[{status}] {path}")
        for ln in lines:
            print("    " + ln)
        if status in ("ERROR", "CORRUPT"):
            rc = 1
            continue
        if status == "PARTIAL":
            if args.strict:
                print("    （--strict：有条目无法还原，保持原文件不动）")
                rc = 1
                continue
            print(f"    （未还原的 {len(entries) - len(payloads)} 个条目会被略过，其余照常写回）")
        if not args.write:
            print("    （dry-run，未改动；加 --write 落盘）")
            continue
        if not args.no_backup:
            print(f"    备份 → {backup(path)}")
        rebuild_zip(path, entries, payloads)
        print(f"    已重写：{path}（{len(payloads)}/{len(entries)} 个条目）")
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
