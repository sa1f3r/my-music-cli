//! Optional MP3 encoder: LAME is not built into the player. On Windows it is downloaded on
//! request (unofficial LAME 3.100 build from github.com/Chocobo1/lame_win32-build, checked
//! against its published SHA-256); elsewhere `lame` from the package manager is used.

#[cfg(not(target_os = "android"))]
use crate::config::app_data_dir;
use crate::core::audio::decode::{DecodeStep, TrackDecoder};
use crate::core::types::{Playable, TrackSource};
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(not(target_os = "android"))]
const LAME_BIN: &str = if cfg!(windows) { "lame.exe" } else { "lame" };

#[cfg(not(target_os = "android"))]
fn managed_dir() -> PathBuf {
    app_data_dir().join("bin").join("lame")
}

/// On Android LAME is compiled into the app (android/jni), so it is always there.
#[cfg(target_os = "android")]
pub fn find_lame() -> Option<PathBuf> {
    Some(PathBuf::from("builtin"))
}

/// The installed LAME, if any: the player's own copy, next to the player, or on PATH.
#[cfg(not(target_os = "android"))]
pub fn find_lame() -> Option<PathBuf> {
    let mut dirs = vec![managed_dir()];
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .map(|dir| dir.join(LAME_BIN))
        .find(|candidate| candidate.is_file())
}

/// Downloads LAME into the player's data folder. Returns the path to `lame.exe`.
#[cfg(windows)]
pub fn install_lame() -> Result<PathBuf, String> {
    use std::io::Read;
    use std::time::Duration;
    const BASE: &str = "https://github.com/Chocobo1/lame_win32-build/releases/latest/download/";
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent("term-player/0.1")
        .build()
        .new_agent();
    let fetch = |name: &str| -> Result<Vec<u8>, String> {
        let mut resp = agent
            .get(&format!("{BASE}{name}"))
            .call()
            .map_err(|e| format!("Не удалось скачать LAME: {e}"))?;
        let mut bytes = Vec::new();
        resp.body_mut()
            .as_reader()
            .take(64 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Ошибка загрузки LAME: {e}"))?;
        Ok(bytes)
    };
    let archive = fetch("lame.exe")?;
    let expected = String::from_utf8_lossy(&fetch("lame.exe.sha256")?)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if expected.len() != 64 || hex(&sha256(&archive)) != expected {
        return Err("LAME: контрольная сумма не совпала, файл не установлен".into());
    }

    // The release is a 7-Zip self-extractor with win32\ and x64\ folders inside.
    let work = std::env::temp_dir().join(format!("term-player-lame-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        let sfx = work.join("lame-sfx.exe");
        std::fs::write(&sfx, &archive).map_err(|e| e.to_string())?;
        let out = work.join("x");
        let status = Command::new(&sfx)
            .arg("-y")
            .arg(format!("-o{}", out.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("Не удалось распаковать LAME: {e}"))?;
        let arch = if cfg!(target_pointer_width = "64") {
            "x64"
        } else {
            "win32"
        };
        let unpacked = out.join(arch);
        if !status.success() || !unpacked.join(LAME_BIN).is_file() {
            return Err("Не удалось распаковать LAME".to_owned());
        }
        let dest = managed_dir();
        std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        for entry in std::fs::read_dir(&unpacked).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let keep = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("dll"));
            if keep && let Some(name) = path.file_name() {
                std::fs::copy(&path, dest.join(name)).map_err(|e| e.to_string())?;
            }
        }
        Ok(dest.join(LAME_BIN))
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

#[cfg(target_os = "android")]
pub fn install_lame() -> Result<PathBuf, String> {
    Ok(PathBuf::from("builtin"))
}

#[cfg(all(not(windows), not(target_os = "android")))]
pub fn install_lame() -> Result<PathBuf, String> {
    Err("Установи lame через пакетный менеджер (например, apt/pacman/brew install lame)".into())
}

/// Re-encodes any audio file the player can open into MP3 (CBR 320k, quality 2), with the
/// LAME library built into the Android app.
#[cfg(target_os = "android")]
pub fn encode_mp3(_lame: &Path, src: &Path, dst: &Path) -> Result<(), String> {
    use std::ffi::{c_int, c_short, c_uchar, c_void};
    unsafe extern "C" {
        fn lame_init() -> *mut c_void;
        fn lame_set_in_samplerate(l: *mut c_void, rate: c_int) -> c_int;
        fn lame_set_num_channels(l: *mut c_void, channels: c_int) -> c_int;
        fn lame_set_brate(l: *mut c_void, kbps: c_int) -> c_int;
        fn lame_set_quality(l: *mut c_void, q: c_int) -> c_int;
        fn lame_set_mode(l: *mut c_void, mode: c_int) -> c_int;
        fn lame_set_bWriteVbrTag(l: *mut c_void, on: c_int) -> c_int;
        fn lame_set_write_id3tag_automatic(l: *mut c_void, on: c_int);
        fn lame_init_params(l: *mut c_void) -> c_int;
        fn lame_encode_buffer_interleaved(
            l: *mut c_void,
            pcm: *mut c_short,
            frames: c_int,
            out: *mut c_uchar,
            out_size: c_int,
        ) -> c_int;
        fn lame_encode_flush(l: *mut c_void, out: *mut c_uchar, out_size: c_int) -> c_int;
        fn lame_close(l: *mut c_void) -> c_int;
    }
    struct Lame(*mut c_void);
    impl Drop for Lame {
        fn drop(&mut self) {
            unsafe { lame_close(self.0) };
        }
    }

    const RATE: u32 = 48_000;
    const JOINT_STEREO: c_int = 1;
    let playable = Playable {
        track_id: 0,
        source: TrackSource::Local(src.to_path_buf()),
        title: String::new(),
        artist: String::new(),
        duration_ms: None,
    };
    let mut decoder = TrackDecoder::open(&playable, RATE, 2, None)?;
    decoder.ignore_speed_knob();

    let lame = Lame(unsafe { lame_init() });
    if lame.0.is_null() {
        return Err("LAME не запускается".into());
    }
    unsafe {
        lame_set_in_samplerate(lame.0, RATE as c_int);
        lame_set_num_channels(lame.0, 2);
        lame_set_brate(lame.0, 320);
        lame_set_mode(lame.0, JOINT_STEREO);
        lame_set_quality(lame.0, 2);
        lame_set_bWriteVbrTag(lame.0, 0);
        lame_set_write_id3tag_automatic(lame.0, 0);
        if lame_init_params(lame.0) < 0 {
            return Err("LAME не принял параметры".into());
        }
    }
    let mut file = std::io::BufWriter::new(std::fs::File::create(dst).map_err(|e| e.to_string())?);
    let mut frames = 0usize;
    let mut pcm: Vec<i16> = Vec::new();
    let mut mp3: Vec<u8> = Vec::new();
    loop {
        let block = match decoder.next_block(0) {
            DecodeStep::Block(block) => block,
            DecodeStep::Eof => break,
            DecodeStep::Error(e) => return Err(e),
        };
        let n = block.valid_frames;
        if n == 0 {
            continue;
        }
        frames += n;
        pcm.clear();
        pcm.extend(
            block.samples[..n * 2]
                .iter()
                .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16),
        );
        mp3.resize(n * 5 / 4 + 7200, 0);
        let written = unsafe {
            lame_encode_buffer_interleaved(
                lame.0,
                pcm.as_mut_ptr(),
                n as c_int,
                mp3.as_mut_ptr(),
                mp3.len() as c_int,
            )
        };
        if written < 0 {
            return Err(format!("LAME прервался ({written})"));
        }
        file.write_all(&mp3[..written as usize])
            .map_err(|e| e.to_string())?;
    }
    mp3.resize(7200, 0);
    let written = unsafe { lame_encode_flush(lame.0, mp3.as_mut_ptr(), mp3.len() as c_int) };
    if written > 0 {
        file.write_all(&mp3[..written as usize])
            .map_err(|e| e.to_string())?;
    }
    file.flush().map_err(|e| e.to_string())?;
    if frames == 0 {
        return Err("в файле нет звука".into());
    }
    Ok(())
}

/// Re-encodes any audio file the player can open into MP3 (CBR 320k, LAME `-q 2`).
#[cfg(not(target_os = "android"))]
pub fn encode_mp3(lame: &Path, src: &Path, dst: &Path) -> Result<(), String> {
    const RATE: u32 = 48_000;
    let playable = Playable {
        track_id: 0,
        source: TrackSource::Local(src.to_path_buf()),
        title: String::new(),
        artist: String::new(),
        duration_ms: None,
    };
    let mut decoder = TrackDecoder::open(&playable, RATE, 2, None)?;
    decoder.ignore_speed_knob();

    let mut cmd = Command::new(lame);
    cmd.args([
        "-r",
        "-s",
        "48",
        "--bitwidth",
        "16",
        "--signed",
        "--little-endian",
        "-m",
        "j",
        "-b",
        "320",
        "-q",
        "2",
        "--silent",
        "-",
    ])
    .arg(dst)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("LAME не запускается: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("LAME не принимает звук")?;

    let mut frames = 0usize;
    let mut pcm: Vec<u8> = Vec::new();
    let fed = loop {
        let block = match decoder.next_block(0) {
            DecodeStep::Block(block) => block,
            DecodeStep::Eof => break Ok(()),
            DecodeStep::Error(e) => break Err(e),
        };
        frames += block.valid_frames;
        pcm.clear();
        for &s in &block.samples[..block.valid_frames * 2] {
            pcm.extend(((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        if let Err(e) = stdin.write_all(&pcm) {
            break Err(format!("LAME прервался: {e}"));
        }
    };
    drop(stdin);
    let status = child.wait().map_err(|e| e.to_string())?;
    fed?;
    if !status.success() {
        return Err(format!("LAME завершился с ошибкой ({status})"));
    }
    if frames == 0 {
        return Err("в файле нет звука".into());
    }
    Ok(())
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend(((data.len() as u64) * 8).to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(add);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_digests() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 1000])),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    /// Run by hand (installs for real): MUSIC_CLI_INSTALL_LAME=1 cargo test real_install
    #[test]
    fn real_install_puts_a_working_lame_in_the_data_folder() {
        if std::env::var_os("MUSIC_CLI_INSTALL_LAME").is_none() {
            return;
        }
        let lame = install_lame().unwrap();
        eprintln!("installed: {}", lame.display());
        assert_eq!(find_lame().as_deref(), Some(lame.as_path()));
    }

    /// Run by hand: MUSIC_CLI_LAME=path\to\lame.exe MUSIC_CLI_WEBM=file.webm cargo test real_mp3
    #[test]
    fn real_mp3_encode_keeps_the_length() {
        let (Some(lame), Some(src)) = (
            std::env::var_os("MUSIC_CLI_LAME"),
            std::env::var_os("MUSIC_CLI_WEBM"),
        ) else {
            return;
        };
        let dst = std::env::temp_dir().join(format!("encode-{}.mp3", std::process::id()));
        encode_mp3(Path::new(&lame), Path::new(&src), &dst).unwrap();
        crate::core::stream::save::write_tags(
            &dst,
            &crate::core::stream::save::SavedTags {
                artist: "Artist".into(),
                title: "Title".into(),
                album: String::new(),
                year: Some(2005),
            },
            None,
        )
        .unwrap();
        eprintln!("mp3: {}", dst.display());
        assert!(std::fs::metadata(&dst).unwrap().len() > 100_000);
    }
}
