//! 路径规范化（架构文档 8.3，W1.6）。
//!
//! 处理顺序（与文档一致，不可调换）：
//! 1. 拒绝 NUL / 控制字符
//! 2. 拒绝超长（>1024 字节）或段数 > 64
//! 3. 必须以 '/' 开头；拒绝 '//'、'/./'、'/../'
//! 4. 逐段检查：'..'、'.'、空段、保留名（.trash）→ 400
//! 5. 拒绝 '\' 与盘符前缀
//! 6. 百分号解码一次后重新执行 1~5；解码后残留 '%' 或非法 UTF-8 → 400
//! 7. 输出 NormalizedPath：以 '/' 开头、无尾斜杠、段间单斜杠
//! 8. 内核 openat2(RESOLVE_BENEATH|RESOLVE_NO_SYMLINKS) 二次约束（在 pfs-fs）

use crate::error::PfsError;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_PATH_DEPTH: usize = 64;

/// 保留名：用户视角路径中不允许出现的段。
const RESERVED_SEGMENTS: &[&str] = &[".trash"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NormalizedPath(String);

impl NormalizedPath {
    /// 根路径 "/"。
    pub fn root() -> Self {
        NormalizedPath("/".to_string())
    }

    /// 由已规范化的字符串直接构造（仅用于内部/测试；外部输入必须走 normalize_user_path）。
    pub fn from_str_unchecked(s: &str) -> Self {
        debug_assert!(s.starts_with('/'));
        NormalizedPath(s.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_root(&self) -> bool {
        self.0 == "/"
    }

    /// 路径段（根路径返回空切片）。
    pub fn segments(&self) -> Vec<&str> {
        if self.is_root() {
            return Vec::new();
        }
        self.0[1..].split('/').collect()
    }

    /// 父目录路径；根路径的父目录仍是根。
    pub fn parent(&self) -> NormalizedPath {
        if self.is_root() {
            return NormalizedPath::root();
        }
        match self.0.rfind('/') {
            Some(0) | None => NormalizedPath::root(),
            Some(i) => NormalizedPath(self.0[..i].to_string()),
        }
    }

    /// 文件名（最后一段）；根路径返回 None。
    pub fn file_name(&self) -> Option<&str> {
        if self.is_root() {
            return None;
        }
        self.0.rsplit('/').next()
    }

    /// 拼接子路径（child 必须是单段名，不含 '/'）。
    pub fn join(&self, child: &str) -> Result<NormalizedPath, PfsError> {
        if child.is_empty() || child.contains('/') || child == "." || child == ".." {
            return Err(PfsError::BadRequest("invalid path segment".into()));
        }
        if self.is_root() {
            Ok(NormalizedPath(format!("/{child}")))
        } else {
            Ok(NormalizedPath(format!("{}/{child}", self.0)))
        }
    }

    /// 判断 self 是否等于 base 或位于 base 之下（按路径段前缀，非字符串前缀）。
    /// 用于分享目录范围校验（7.7）。
    pub fn is_within(&self, base: &NormalizedPath) -> bool {
        if base.is_root() {
            return true;
        }
        if self.0 == base.0 {
            return true;
        }
        self.0.starts_with(&base.0) && self.0.as_bytes().get(base.0.len()) == Some(&b'/')
    }

    /// 相对用户根目录的路径（去掉前导 '/'），供 pfs-fs 使用。
    pub fn relative(&self) -> &str {
        if self.is_root() {
            ""
        } else {
            &self.0[1..]
        }
    }
}

impl fmt::Display for NormalizedPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 百分号解码一次。非法转义或非法 UTF-8 → 400。
fn percent_decode_once(input: &str) -> Result<String, PfsError> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(PfsError::BadRequest("invalid percent-encoding".into()));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| PfsError::BadRequest("invalid percent-encoding".into()))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| PfsError::BadRequest("invalid percent-encoding".into()))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| PfsError::BadRequest("invalid utf-8 after decoding".into()))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 单次校验（不含百分号解码）。返回规范化后的字符串。
fn validate_once(input: &str) -> Result<String, PfsError> {
    // 1. NUL / 控制字符
    if input.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(PfsError::BadRequest("control character in path".into()));
    }
    // 2. 长度与段数
    if input.len() > MAX_PATH_BYTES {
        return Err(PfsError::BadRequest("path too long".into()));
    }
    // 5. 反斜杠与盘符前缀
    if input.contains('\\') {
        return Err(PfsError::BadRequest("backslash not allowed".into()));
    }
    if input.len() >= 2 && input.as_bytes()[1] == b':' {
        return Err(PfsError::BadRequest("drive prefix not allowed".into()));
    }
    // 3. 必须以 '/' 开头
    if !input.starts_with('/') {
        return Err(PfsError::BadRequest("path must be absolute".into()));
    }
    if input == "/" {
        return Ok("/".to_string());
    }
    // 3. 拒绝 '//'、'/./'、'/../'（含结尾的 '/.'、'/..'）
    if input.contains("//") || input.contains("/./") || input.contains("/../") {
        return Err(PfsError::BadRequest("non-canonical path".into()));
    }
    if input.ends_with("/.") || input.ends_with("/..") {
        return Err(PfsError::BadRequest("non-canonical path".into()));
    }
    // 4. 逐段检查
    let body = &input[1..];
    let segs: Vec<&str> = body.split('/').collect();
    if segs.len() > MAX_PATH_DEPTH {
        return Err(PfsError::BadRequest("path too deep".into()));
    }
    for seg in &segs {
        if seg.is_empty() {
            return Err(PfsError::BadRequest("empty path segment".into()));
        }
        if *seg == "." || *seg == ".." {
            return Err(PfsError::BadRequest("dot segment not allowed".into()));
        }
        if RESERVED_SEGMENTS.contains(seg) {
            return Err(PfsError::BadRequest("reserved path segment".into()));
        }
    }
    // 7. 输出：无尾斜杠、段间单斜杠
    Ok(format!("/{}", segs.join("/")))
}

/// 规范化用户提交的路径（8.3 全流程）。
pub fn normalize_user_path(input: &str) -> Result<NormalizedPath, PfsError> {
    // 6. 先做一次百分号解码，再执行 1~5
    let decoded = percent_decode_once(input)?;
    // 解码后残留 '%' → 400（防止二次编码绕过）
    if decoded.contains('%') {
        return Err(PfsError::BadRequest("residual percent-encoding".into()));
    }
    let normalized = validate_once(&decoded)?;
    Ok(NormalizedPath(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(p: &str) -> String {
        normalize_user_path(p).unwrap().as_str().to_string()
    }
    fn err(p: &str) {
        assert!(normalize_user_path(p).is_err(), "expected reject: {p:?}");
    }

    #[test]
    fn accepts_canonical_paths() {
        assert_eq!(ok("/"), "/");
        assert_eq!(ok("/docs"), "/docs");
        assert_eq!(ok("/docs/a.pdf"), "/docs/a.pdf");
        assert_eq!(ok("/a/b/c/d.txt"), "/a/b/c/d.txt");
        assert_eq!(ok("/中文/报告 2026.pdf"), "/中文/报告 2026.pdf");
    }

    #[test]
    fn rejects_traversal_vectors() {
        for p in [
            "/../etc/passwd",
            "/docs/../../etc/passwd",
            "/docs/..",
            "/docs/.",
            "/./docs",
            "/docs//a.pdf",
            "docs/a.pdf",
            "/docs/a.pdf/",
            "/docs/./a.pdf",
            "/docs/../a.pdf",
        ] {
            err(p);
        }
    }

    #[test]
    fn rejects_percent_encoded_traversal() {
        for p in [
            "/%2e%2e/etc/passwd",
            "/docs/%2e%2e/%2e%2e/etc/passwd",
            "/docs/%2E%2E/a",
            "/%2e%2e%2fetc%2fpasswd",
            "/docs/%252e%252e/a", // 二次编码：解码后残留 '%'
            "/docs/%2",           // 截断转义
            "/docs/%zz",          // 非法十六进制
            "/docs/%ff",          // 非法 UTF-8
        ] {
            err(p);
        }
    }

    #[test]
    fn rejects_control_chars_and_nul() {
        err("/docs/a\0b");
        err("/docs/a\nb");
        err("/docs/a\tb");
        err("/docs/a\x1fb");
        err("/docs/a\x7fb");
    }

    #[test]
    fn rejects_backslash_and_drive_prefix() {
        err("/docs\\a.pdf");
        err("C:/docs/a.pdf");
        err("C:\\docs\\a.pdf");
    }

    #[test]
    fn rejects_reserved_segments() {
        err("/.trash");
        err("/.trash/20001/a.pdf");
        err("/docs/.trash/a");
    }

    #[test]
    fn rejects_too_long_and_too_deep() {
        let long = format!("/{}", "a".repeat(MAX_PATH_BYTES));
        err(&long);
        let deep = format!("/{}", vec!["a"; MAX_PATH_DEPTH + 1].join("/"));
        err(&deep);
        let ok_deep = format!("/{}", vec!["a"; MAX_PATH_DEPTH].join("/"));
        assert!(normalize_user_path(&ok_deep).is_ok());
    }

    #[test]
    fn parent_and_file_name() {
        let p = normalize_user_path("/docs/a.pdf").unwrap();
        assert_eq!(p.parent().as_str(), "/docs");
        assert_eq!(p.file_name(), Some("a.pdf"));
        let d = normalize_user_path("/docs").unwrap();
        assert_eq!(d.parent().as_str(), "/");
        assert_eq!(d.file_name(), Some("docs"));
        assert_eq!(NormalizedPath::root().parent().as_str(), "/");
        assert_eq!(NormalizedPath::root().file_name(), None);
    }

    #[test]
    fn is_within_uses_segment_prefix_not_string_prefix() {
        let base = normalize_user_path("/docs").unwrap();
        assert!(normalize_user_path("/docs").unwrap().is_within(&base));
        assert!(normalize_user_path("/docs/a.pdf").unwrap().is_within(&base));
        assert!(normalize_user_path("/docs/sub/a.pdf").unwrap().is_within(&base));
        // 字符串前缀相同但段不同 → 不在范围内
        assert!(!normalize_user_path("/docs2/a.pdf").unwrap().is_within(&base));
        assert!(!normalize_user_path("/doc").unwrap().is_within(&base));
        assert!(!normalize_user_path("/").unwrap().is_within(&base));
        // 根分享包含一切
        assert!(normalize_user_path("/x/y").unwrap().is_within(&NormalizedPath::root()));
    }

    #[test]
    fn join_and_relative() {
        let p = normalize_user_path("/docs").unwrap();
        assert_eq!(p.join("a.pdf").unwrap().as_str(), "/docs/a.pdf");
        assert_eq!(NormalizedPath::root().join("a.pdf").unwrap().as_str(), "/a.pdf");
        assert!(p.join("../x").is_err());
        assert!(p.join("a/b").is_err());
        assert_eq!(p.relative(), "docs");
        assert_eq!(NormalizedPath::root().relative(), "");
    }
}
