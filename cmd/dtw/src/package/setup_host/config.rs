//! Bounded Unix configuration I/O and byte spans for targeted JSON/JSONC edits.
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, Metadata, OpenOptions},
    io::{self, Read, Write},
    ops::Range,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

const MAX_CONFIG: usize = 1024 * 1024;

pub(super) fn read_config(path: &Path, uid: u32) -> Option<(String, Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let attr = file.metadata().ok()?;
    if !attr.is_file() || attr.uid() != uid || attr.mode() & 0o022 != 0 || attr.nlink() != 1 {
        return None;
    }
    let mut text = String::new();
    file.take((MAX_CONFIG + 1) as u64)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= MAX_CONFIG).then_some((text, attr))
}

pub(super) fn same_config(path: &Path, uid: u32, text: &str, attr: &Metadata) -> bool {
    read_config(path, uid).is_some_and(|(current, metadata)| {
        current == text
            && metadata.dev() == attr.dev()
            && metadata.ino() == attr.ino()
            && metadata.mode() == attr.mode()
    })
}

pub(super) fn write_new(path: &Path, text: &str, permissions: u32) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|_| file.set_permissions(fs::Permissions::from_mode(permissions)))
        .and_then(|_| file.sync_all());
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

// Keep original byte offsets. Only comments and trailing commas are masked
// for serde_json validation; the resulting JSON is never used for writes.
pub(super) struct JsoncSpans {
    json: Vec<u8>,
    tokens: Vec<Range<usize>>,
}

impl JsoncSpans {
    pub(super) fn new(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let mut json = bytes.to_vec();
        let mut tokens: Vec<Range<usize>> = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            i += 1;
            match bytes[start] {
                b' ' | b'\n' | b'\r' | b'\t' => continue,
                b'/' if bytes.get(i) == Some(&b'/') => {
                    i += bytes[i..]
                        .iter()
                        .position(|b| matches!(b, b'\r' | b'\n'))
                        .unwrap_or(bytes.len() - i);
                    json[start..i].fill(b' ');
                    continue;
                }
                b'/' if bytes.get(i) == Some(&b'*') => {
                    i += 1;
                    i += bytes[i..].windows(2).position(|pair| pair == b"*/")? + 2;
                    json[start..i].fill(b' ');
                    continue;
                }
                b'"' => loop {
                    match *bytes.get(i)? {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                },
                b'}' | b']' => {
                    if tokens.len() > 1 {
                        let comma = &tokens[tokens.len() - 1];
                        let preceding = bytes[tokens[tokens.len() - 2].start];
                        if bytes[comma.start] == b',' && !b"{[,".contains(&preceding) {
                            json[comma.start] = b' ';
                            tokens.pop();
                        }
                    }
                }
                b'{' | b'[' | b':' | b',' => (),
                _ => {
                    while bytes
                        .get(i)
                        .is_some_and(|b| !b" \r\n\t{}[]:,/\"".contains(b))
                    {
                        i += 1;
                    }
                }
            }
            tokens.push(start..i);
        }
        serde_json::from_slice::<Value>(&json).ok()?;
        Some(Self { json, tokens })
    }

    fn kind(&self, i: usize) -> u8 {
        self.json[self.tokens[i].start]
    }

    fn end(&self, at: usize) -> usize {
        if !matches!(self.kind(at), b'{' | b'[') {
            return at + 1;
        }
        let mut depth = 1;
        for i in at + 1..self.tokens.len() {
            match self.kind(i) {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                _ => (),
            }
            if depth == 0 {
                return i + 1;
            }
        }
        unreachable!("validated JSON value")
    }

    pub(super) fn value(&self, at: usize) -> Option<Value> {
        serde_json::from_slice(&self.json[self.tokens[at].start..self.tokens[self.end(at) - 1].end])
            .ok()
    }

    pub(super) fn string(&self, at: usize) -> Option<String> {
        serde_json::from_slice(&self.json[self.tokens[at].clone()]).ok()
    }

    pub(super) fn fields(&self, at: usize) -> Option<BTreeMap<String, usize>> {
        if self.kind(at) != b'{' {
            return None;
        }
        let mut fields = BTreeMap::new();
        let mut i = at + 1;
        while self.kind(i) != b'}' {
            if fields.insert(self.string(i)?, i + 2).is_some() {
                return None;
            }
            i = self.end(i + 2);
            if self.kind(i) == b',' {
                i += 1;
            }
        }
        Some(fields)
    }

    pub(super) fn elements(&self, at: usize) -> Option<Vec<usize>> {
        if self.kind(at) != b'[' {
            return None;
        }
        let mut items = Vec::new();
        let mut i = at + 1;
        while self.kind(i) != b']' {
            items.push(i);
            i = self.end(i);
            if self.kind(i) == b',' {
                i += 1;
            }
        }
        Some(items)
    }

    pub(super) fn replace(&self, at: usize, value: &str) -> (Range<usize>, String) {
        (
            self.tokens[at].clone(),
            serde_json::to_string(value).expect("string is serializable"),
        )
    }

    pub(super) fn insert(&self, at: usize, contents: &str) -> (Range<usize>, String) {
        let offset = self.tokens[at].end;
        let separator = if matches!(self.kind(at + 1), b'}' | b']') {
            ""
        } else {
            ","
        };
        (offset..offset, format!("\n{contents}{separator}\n"))
    }
}
