use std::io::{self, Read, Seek, SeekFrom, Write};

use flate2::{CrcReader, read::DeflateDecoder};

use super::MAX_ZIP_BYTES;

struct Member {
    offset: u64,
    compressed: u64,
    size: u64,
    crc: u32,
    method: u16,
}

fn field16(header: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([header[offset], header[offset + 1]])
}

fn field32(header: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        header[offset..offset + 4]
            .try_into()
            .expect("fixed ZIP field"),
    )
}

fn read_at(source: &mut (impl Read + Seek), offset: u64, buffer: &mut [u8]) -> Result<(), String> {
    source
        .seek(SeekFrom::Start(offset))
        .and_then(|_| source.read_exact(buffer))
        .map_err(|error| format!("读取 ZIP 归档失败：{error}"))
}

fn directory(source: &mut (impl Read + Seek)) -> Result<(u64, u64, u16), String> {
    let length = source
        .seek(SeekFrom::End(0))
        .map_err(|error| format!("定位 ZIP 归档失败：{error}"))?;
    if !(22..=MAX_ZIP_BYTES as u64).contains(&length) {
        return Err("ZIP 归档体积无效。".into());
    }
    let start = length.saturating_sub(22 + u16::MAX as u64);
    let mut tail = vec![0; (length - start) as usize];
    read_at(source, start, &mut tail)?;
    let (position, end) = tail
        .windows(22)
        .enumerate()
        .rev()
        .find(|(offset, record)| {
            record.starts_with(b"PK\x05\x06")
                && offset + 22 + field16(record, 20) as usize == tail.len()
        })
        .ok_or("ZIP 归档缺少中央目录尾记录")?;
    let entries = field16(end, 10);
    let offset = u64::from(field32(end, 16));
    let limit = offset + u64::from(field32(end, 12));
    if field32(end, 4) != 0 || field16(end, 8) != entries || limit > start + position as u64 {
        return Err("ZIP 中央目录范围无效或不支持分卷。".into());
    }
    Ok((offset, limit, entries))
}

fn executable(source: &mut (impl Read + Seek)) -> Result<Member, String> {
    let (mut cursor, limit, count) = directory(source)?;
    let directory_start = cursor;
    let mut name = Vec::new();
    for _ in 0..count {
        let mut header = [0; 46];
        read_at(source, cursor, &mut header)?;
        if !header.starts_with(b"PK\x01\x02") {
            return Err("ZIP 中央目录条目签名无效".into());
        }
        let name_len = field16(&header, 28);
        let name_offset = cursor + 46;
        cursor = name_offset
            + u64::from(name_len)
            + u64::from(field16(&header, 30))
            + u64::from(field16(&header, 32));
        if cursor > limit {
            return Err("ZIP 中央目录条目越界".into());
        }
        name.resize(name_len as usize, 0);
        read_at(source, name_offset, &mut name)?;
        let basename = name.rsplit(|byte| matches!(byte, b'/' | b'\\')).next();
        if !basename.is_some_and(|base| base.eq_ignore_ascii_case(b"glosyn.exe")) {
            continue;
        }
        let compressed = u64::from(field32(&header, 20));
        let size = u64::from(field32(&header, 24));
        if !(2..=MAX_ZIP_BYTES as u64).contains(&size) {
            return Err("目标文件解压体积无效。".into());
        }
        let local_offset = u64::from(field32(&header, 42));
        let mut local = [0; 30];
        read_at(source, local_offset, &mut local)?;
        let flags = field16(&header, 8);
        let method = field16(&header, 10);
        if !local.starts_with(b"PK\x03\x04")
            || flags & 1 != 0
            || field16(&local, 6) != flags
            || field16(&local, 8) != method
            || field16(&local, 26) != name_len
            || (flags & 8 == 0 && local[14..26] != header[16..28])
        {
            return Err("ZIP 本地文件头与目录不匹配或使用了加密。".into());
        }
        let offset = local_offset + 30 + u64::from(name_len) + u64::from(field16(&local, 28));
        if offset + compressed > directory_start {
            return Err("ZIP 压缩数据越界".into());
        }
        let mut local_name = vec![0; name.len()];
        read_at(source, local_offset + 30, &mut local_name)?;
        if local_name != name {
            return Err("ZIP 文件名与目录不匹配。".into());
        }
        return Ok(Member {
            offset,
            compressed,
            size,
            crc: field32(&header, 16),
            method,
        });
    }
    Err("压缩包中未找到 glosyn.exe".into())
}

fn copy_checked(input: impl Read, output: &mut impl Write, member: &Member) -> Result<u64, String> {
    let mut reader = CrcReader::new(input.take(member.size + 1));
    let mut magic = [0; 2];
    reader
        .read_exact(&mut magic)
        .map_err(|error| format!("读取程序头失败：{error}"))?;
    if magic != *b"MZ" {
        return Err("发布包中的 Windows 程序无效。".into());
    }
    let copied = output
        .write_all(&magic)
        .and_then(|()| io::copy(&mut reader, output))
        .map_err(|error| format!("解压或写入 glosyn.exe 失败：{error}"))?
        + 2;
    if copied != member.size {
        return Err("ZIP 解压后文件大小与记录不符".into());
    }
    if reader.crc().sum() != member.crc {
        return Err("ZIP 文件 CRC-32 校验失败".into());
    }
    Ok(copied)
}

pub(super) fn extract_executable(
    source: &mut (impl Read + Seek),
    output: &mut impl Write,
) -> Result<u64, String> {
    let member = executable(source)?;
    source
        .seek(SeekFrom::Start(member.offset))
        .map_err(|error| format!("定位程序失败：{error}"))?;
    let compressed = source.take(member.compressed);
    match member.method {
        0 if member.compressed == member.size => copy_checked(compressed, output, &member),
        0 => Err("ZIP 存储条目长度不符。".into()),
        8 => copy_checked(DeflateDecoder::new(compressed), output, &member),
        method => Err(format!("不支持的 ZIP 压缩算法（method={method}）")),
    }
}
