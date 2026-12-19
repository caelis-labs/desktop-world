// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc. (adapted portions)
//! Group-zero XTest insertion. Batching, high-to-low spare selection, client
//! pacing and delayed release adapted from Cua AI, Inc. (MIT).
//! See THIRD_PARTY_NOTICES.md for the pinned source and license.
use super::*;
use std::{
    io::{Read, Write},
    os::{
        fd::{BorrowedFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
};

type Rows = Vec<(u8, u32)>;
struct Batch {
    rows: Rows,
    events: Vec<Vec<InputEvent>>,
}

fn symbol(c: char) -> u32 {
    match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        _ if c as u32 <= 255 => c as u32,
        _ => 0x01000000 | c as u32,
    }
}

fn batches(
    text: &str,
    min: u8,
    per: usize,
    map: &[u32],
    modifiers: &[u8],
) -> Result<Vec<Batch>, Error> {
    if !input_sequence::valid_text(text, false) {
        return Err(failed("Invalid text"));
    }
    let mut known = HashMap::new();
    let mut free = Vec::new();
    for (i, row) in map.chunks_exact(per).enumerate() {
        let code = min + i as u8;
        if code > 8 && !modifiers.contains(&code) && row.iter().all(|s| *s == 0) {
            free.push(code);
        }
        for (level, sym) in row.iter().take(2).enumerate() {
            if *sym != 0 {
                known.entry(*sym).or_insert((code, level == 1));
            }
        }
    }
    // Bound each server grab and avoid leaving an early Unicode row
    // borrowed throughout a very long suffix.
    free.drain(..free.len().saturating_sub(32));
    let mut result = vec![];
    let mut batch = Batch {
        rows: vec![],
        events: vec![],
    };
    for c in input_sequence::normalized_text(text).chars() {
        if batch.events.len() >= 512 && !batch.rows.is_empty() {
            result.push(batch);
            batch = Batch {
                rows: vec![],
                events: vec![],
            };
        }
        let sym = symbol(c);
        let (code, shifted) = if let Some(key) = known.get(&sym) {
            *key
        } else if let Some(&(code, _)) = batch.rows.iter().find(|(_, s)| *s == sym) {
            (code, false)
        } else {
            if free.is_empty() || c.is_control() || c.is_ascii() {
                return Err(diagnostic(
                    "keyboard_mapping_unsupported",
                    "Missing mapped key or no free non-modifier code for Unicode. No input sent. Only for full replacement, use an advertised setValue and verify with readText.",
                ));
            }
            if batch.rows.len() == free.len() {
                result.push(batch);
                batch = Batch {
                    rows: vec![],
                    events: vec![],
                };
            }
            let code = free[free.len() - 1 - batch.rows.len()];
            batch.rows.push((code, sym));
            (code, false)
        };
        let mut events = vec![
            (KEY_PRESS_EVENT, code, 0, 0),
            (KEY_RELEASE_EVENT, code, 0, 0),
        ];
        if shifted {
            let shift = known.get(&0xffe1).ok_or(Error::UnsupportedCapability)?.0;
            events.insert(0, (KEY_PRESS_EVENT, shift, 0, 0));
            events.push((KEY_RELEASE_EVENT, shift, 0, 0));
        }
        batch.events.push(events);
    }
    result.push(batch);
    Ok(result)
}

pub(super) fn keyboard(conn: &RustConnection) -> Result<GetKeyboardMappingReply, Error> {
    let min = conn.setup().min_keycode;
    let count = conn.setup().max_keycode - min + 1;
    let map = conn
        .get_keyboard_mapping(min, count)
        .map_err(failed)?
        .reply()
        .map_err(failed)?;
    if map.keysyms_per_keycode == 0
        || map.keysyms.len() != count as usize * map.keysyms_per_keycode as usize
    {
        return Err(failed("Malformed keyboard map"));
    }
    Ok(map)
}

fn row(conn: &RustConnection, code: u8) -> Result<Vec<u32>, Error> {
    Ok(conn
        .get_keyboard_mapping(code, 1)
        .map_err(failed)?
        .reply()
        .map_err(failed)?
        .keysyms)
}

fn bound(values: &[u32], sym: u32) -> bool {
    values.first() == Some(&sym) && values.iter().all(|s| *s == sym || *s == 0)
}

// Keep compare and change together. No client waits, sleeps or input under
// the server grab. Never overwrite a row taken by another layout manager.
fn change(
    conn: &RustConnection,
    rows: &[(u8, u32)],
    install: bool,
    touched: &mut usize,
) -> Result<(), Error> {
    conn.grab_server()
        .map_err(failed)?
        .check()
        .map_err(failed)?;
    let result = (|| {
        let mut conflict = false;
        let mods = conn
            .get_modifier_mapping()
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let held = conn
            .query_keymap()
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        for &(code, sym) in rows {
            let old = row(conn, code)?;
            let empty = old.iter().all(|v| *v == 0);
            if install {
                if !empty
                    || mods.keycodes.contains(&code)
                    || held.keys[code as usize / 8] & (1 << (code % 8)) != 0
                {
                    return Err(Error::Busy);
                }
            } else if empty {
                continue;
            } else if !bound(&old, sym) {
                conflict = true;
                continue;
            }
            let new = vec![if install { sym } else { 0 }; old.len()];
            conn.change_keyboard_mapping(1, code, new.len() as u8, &new)
                .map_err(failed)?
                .check()
                .map_err(failed)?;
            *touched += 1;
            let actual = row(conn, code)?;
            let verified = if install {
                bound(&actual, sym)
            } else {
                actual.iter().all(|s| *s == 0)
            };
            conflict |= !verified;
        }
        if conflict {
            Err(failed("Temporary X11 keymap ownership changed"))
        } else {
            Ok(())
        }
    })();
    conn.ungrab_server()
        .map_err(failed)?
        .check()
        .map_err(failed)?;
    result
}

// The guard shares the open flock description via stdout. Its private
// full-duplex socket is stdin. EOF also runs cleanup after worker SIGKILL.
pub(in crate::backends::linux) fn guard(stamp: &str) -> Result<(), Error> {
    // This role is internal to the image-checked native worker.
    let parent =
        std::fs::metadata(format!("/proc/{}/exe", unsafe { libc::getppid() })).map_err(failed)?;
    let image = std::fs::metadata("/proc/self/exe").map_err(failed)?;
    if (parent.dev(), parent.ino()) != (image.dev(), image.ino()) {
        return Err(Error::Closed);
    }
    let lock = std::fs::metadata("/proc/self/fd/1").map_err(failed)?;
    let expected = std::fs::symlink_metadata(input_sequence::linux_input_lock_path(unsafe {
        libc::geteuid()
    }))
    .map_err(failed)?;
    if !lock.is_file()
        || lock.uid() != unsafe { libc::geteuid() }
        || lock.mode() & 0o077 != 0
        || (lock.dev(), lock.ino()) != (expected.dev(), expected.ino())
        || unsafe { libc::flock(1, libc::LOCK_EX | libc::LOCK_NB) } != 0
    {
        return Err(Error::Busy);
    }
    let mut pipe = UnixStream::from(
        unsafe { BorrowedFd::borrow_raw(0) }
            .try_clone_to_owned()
            .map_err(failed)?,
    );
    // A stopped worker can keep the socket open without making progress.
    // Bound that exposure even if the supervisor also stops responding.
    pipe.set_read_timeout(Some(Duration::from_secs(35)))
        .map_err(failed)?;
    let session = session::Binding::from_env(stamp)?;
    let (conn, _) = session::connect(session.as_ref())?;
    let mut count = [0];
    pipe.read_exact(&mut count).map_err(failed)?;
    if count[0] == 0 || count[0] > 32 {
        return Err(Error::InvalidObservation);
    }
    let mut rows = Rows::new();
    for _ in 0..count[0] {
        let mut b = [0; 5];
        pipe.read_exact(&mut b).map_err(failed)?;
        let code = b[0];
        let sym = u32::from_be_bytes(b[1..].try_into().unwrap());
        if code <= 8
            || char::from_u32(sym & 0xffffff)
                .is_none_or(|c| c.is_control() || c.is_ascii() || symbol(c) != sym)
            || rows.iter().any(|(k, _)| *k == code)
        {
            return Err(Error::InvalidObservation);
        }
        rows.push((code, sym));
    }
    let mut touched = 0;
    let installed = change(&conn, &rows, true, &mut touched);
    if installed.is_ok() && pipe.write_all(&[1]).is_ok() {
        let _ = pipe.read_exact(&mut count);
        std::thread::sleep(Duration::from_millis(150));
    }
    change(&conn, &rows[..touched], false, &mut 0)?;
    installed
}

struct Guard {
    child: Child,
    pipe: UnixStream,
}
impl Guard {
    fn start(conn: &RustConnection, rows: &Rows, lease: &Lease) -> Result<Self, Error> {
        let (mut pipe, child_pipe) = UnixStream::pair().map_err(failed)?;
        pipe.set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(failed)?;
        let lock = lease
            .0
            .as_ref()
            .ok_or(Error::Closed)?
            .try_clone()
            .map_err(failed)?;
        let mut child = Command::new("/proc/self/exe")
            .arg(std::env::args_os().nth(1).unwrap())
            .arg(std::process::id().to_string())
            .arg(std::env::args_os().nth(3).unwrap_or_default())
            .arg("--keymap-guard")
            .stdin(Stdio::from(OwnedFd::from(child_pipe)))
            .stdout(lock)
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(failed)?;
        let ready = (|| {
            pipe.write_all(&[rows.len() as u8])?;
            for (code, sym) in rows {
                pipe.write_all(&[*code])?;
                pipe.write_all(&sym.to_be_bytes())?;
            }
            let mut ack = [0];
            pipe.read_exact(&mut ack)?;
            Ok::<_, std::io::Error>(ack == [1])
        })();
        if !matches!(ready, Ok(true)) {
            drop(pipe);
            // A guard killed during installation cannot run its normal
            // restoration. Only clear rows matching our requested symbols.
            match child.wait() {
                Ok(status) if status.code().is_none() => {
                    if change(conn, rows, false, &mut 0).is_err() {
                        worker::fail_cleanup();
                    }
                }
                Err(_) => worker::fail_cleanup(),
                _ => (),
            }
            return Err(failed("X11 spare mapping was not admitted"));
        }
        Ok(Self { child, pipe })
    }
    fn finish(&mut self) -> bool {
        let _ = self.pipe.shutdown(std::net::Shutdown::Both);
        self.child.wait().is_ok_and(|s| s.success())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() && !self.finish() {
            worker::fail_cleanup();
        }
    }
}

impl Store {
    pub(super) fn type_text(
        &mut self,
        text: &str,
        target: &WindowTarget,
        window: u32,
        lease: &Lease,
        until: Instant,
        dispatched: &mut bool,
    ) -> Result<(), Error> {
        let map = keyboard(&self.conn)?;
        let mods = self
            .conn
            .get_modifier_mapping()
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let plan = batches(
            text,
            self.conn.setup().min_keycode,
            map.keysyms_per_keycode as usize,
            &map.keysyms,
            &mods.keycodes,
        )?;
        self.pixels.retain(|_, p| p.target != *target);
        self.focus(target, window, until, dispatched)?;
        for batch in plan {
            self.input_boundary(target, window, until)?;
            self.idle_input(true)?;
            let guard = if batch.rows.is_empty() {
                None
            } else {
                let _mutation = worker::begin(until)?;
                Some(Guard::start(&self.conn, &batch.rows, lease)?)
            };
            let result = (|| {
                // Qt can advertise _NET_WM_PING without returning an
                // observable pong. Neither that nor a server round trip
                // proves client lookup. Allow MappingNotify to propagate
                // and retain the binding for 150ms after the final key.
                if guard.is_some() {
                    std::thread::sleep(Duration::from_millis(40));
                }
                input_sequence::run(&batch.events, |step| match step {
                    Step::Verify => {
                        self.input_boundary(target, window, until)?;
                        self.idle_input(true)
                    }
                    Step::Dispatch(events) => {
                        if let Some((code, sym)) =
                            batch.rows.iter().find(|(k, _)| *k == events[0].1)
                        {
                            if !bound(&row(&self.conn, *code)?, *sym) {
                                return Err(Error::TargetChanged);
                            }
                        }
                        self.send_segment(target, events, None, until, dispatched)?;
                        std::thread::sleep(Duration::from_millis(3));
                        Ok(())
                    }
                })?;
                Ok(())
            })();
            if let Some(mut g) = guard {
                if !g.finish() {
                    if change(&self.conn, &batch.rows, false, &mut 0).is_err() {
                        worker::fail_cleanup();
                    }
                    return Err(failed("Keyboard mapping restoration interrupted"));
                }
            }
            result?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_reuses_and_batches_only_empty_nonmodifier_rows() {
        let plan = batches(
            "a中中A文测",
            8,
            2,
            &[0, 0, 0, 0, 97, 65, 0, 0, 0, 0, 0xffe1, 0, 0, 42],
            &[11],
        )
        .unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].rows, [(12, 0x1004e2d), (9, 0x1006587)]);
        assert_eq!(plan[0].events[1], plan[0].events[2]);
        assert_eq!(plan[0].events[3].len(), 4);
        assert_eq!(plan[1].rows, [(12, 0x1006d4b)]);
    }
    #[test]
    fn preflight_rejects_entire_unmapped_text() {
        let ascii = batches("aA", 8, 2, &[0xffe1, 0, 97, 65], &[]).unwrap();
        assert!(ascii[0].rows.is_empty());
        for text in ["中文测试", "a中文A"] {
            assert!(
                matches!(batches(text,8,2,&[0,0,97,65,0,1,0,0],&[11]),Err(Error::NativeFailure{code,message}) if code=="keyboard_mapping_unsupported" && message.contains("setValue"))
            );
        }
    }
}
