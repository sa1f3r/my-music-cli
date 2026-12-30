//! JNI entry points for `dev.sa1f3r.music.Native`: start the player engine, push touches
//! and keys into it, and copy out the rendered character grid.

use crossterm::event::KeyModifiers;
use jni_sys::{
    JNI_ERR, JNI_FALSE, JNI_TRUE, JNI_VERSION_1_6, JNIEnv, JavaVM, jboolean, jbyteArray, jclass,
    jfloat, jint, jintArray, jlong, jobject, jsize, jstring,
};
use std::ffi::c_void;
use std::sync::Mutex;
use term_player::mobile::{
    Engine, Frame, Touch, auto_update, key_code, set_yt_dlp, take_request, theme,
};

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
static FRAME: Mutex<Option<Frame>> = Mutex::new(None);

#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(_vm: *mut JavaVM, _reserved: *mut c_void) -> jint {
    JNI_VERSION_1_6
}

/// Reads a Java string (UTF-16, so emoji and Cyrillic survive).
unsafe fn read_string(env: *mut JNIEnv, s: jstring) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe {
        let len = ((**env).GetStringLength.unwrap())(env, s);
        let chars = ((**env).GetStringChars.unwrap())(env, s, std::ptr::null_mut());
        if chars.is_null() {
            return String::new();
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(chars, len as usize));
        ((**env).ReleaseStringChars.unwrap())(env, s, chars);
        text
    }
}

unsafe fn new_string(env: *mut JNIEnv, text: &str) -> jstring {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe { ((**env).NewString.unwrap())(env, utf16.as_ptr(), utf16.len() as jsize) }
}

fn with_engine(f: impl FnOnce(&Engine)) {
    if let Ok(guard) = ENGINE.lock()
        && let Some(engine) = guard.as_ref()
    {
        f(engine);
    }
}

/// Sets up paths and the Android context the audio backend needs. Call once per process,
/// before `start`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_init(
    env: *mut JNIEnv,
    _class: jclass,
    context: jobject,
    home: jstring,
    config: jstring,
    music: jstring,
) -> jint {
    let result = std::panic::catch_unwind(|| unsafe {
        let home = read_string(env, home);
        let config = read_string(env, config);
        let music = read_string(env, music);
        // SAFETY: called once at startup, before the engine thread exists.
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_MUSIC_DIR", &music);
        let _ = std::env::set_current_dir(&home);

        let mut vm: *mut JavaVM = std::ptr::null_mut();
        if ((**env).GetJavaVM.unwrap())(env, &mut vm) != 0 || vm.is_null() {
            return JNI_ERR;
        }
        let global = ((**env).NewGlobalRef.unwrap())(env, context);
        ndk_context::initialize_android_context(vm.cast(), global.cast());
        0
    });
    result.unwrap_or(JNI_ERR)
}

/// Starts the engine with a cols×rows screen, or resizes it if it already runs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_start(
    _env: *mut JNIEnv,
    _class: jclass,
    cols: jint,
    rows: jint,
) {
    let _ = std::panic::catch_unwind(|| {
        let mut guard = ENGINE.lock().unwrap();
        let (c, r) = (cols.clamp(1, 1000) as u16, rows.clamp(1, 1000) as u16);
        match guard.as_ref() {
            Some(engine) if engine.finished().is_none() => engine.resize(c, r),
            _ => *guard = Some(Engine::start(c, r)),
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_running(
    _env: *mut JNIEnv,
    _class: jclass,
) -> u8 {
    let mut running = false;
    with_engine(|e| running = e.finished().is_none());
    if running { JNI_TRUE } else { JNI_FALSE }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_resize(
    _env: *mut JNIEnv,
    _class: jclass,
    cols: jint,
    rows: jint,
) {
    with_engine(|e| e.resize(cols.clamp(1, 1000) as u16, rows.clamp(1, 1000) as u16));
}

/// kind: 0 down, 1 up, 2 drag, 3 wheel up, 4 wheel down.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_touch(
    _env: *mut JNIEnv,
    _class: jclass,
    kind: jint,
    col: jint,
    row: jint,
) {
    let kind = match kind {
        0 => Touch::Down,
        1 => Touch::Up,
        2 => Touch::Drag,
        3 => Touch::ScrollUp,
        _ => Touch::ScrollDown,
    };
    with_engine(|e| e.touch(kind, col.max(0) as u16, row.max(0) as u16));
}

/// `name`: a single character or "enter", "esc", "tab", "backspace", "left", "f5", …
/// `mods`: 1 shift, 2 ctrl, 4 alt.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_key(
    env: *mut JNIEnv,
    _class: jclass,
    name: jstring,
    mods: jint,
) {
    let name = unsafe { read_string(env, name) };
    let Some(code) = key_code(&name) else { return };
    let mut m = KeyModifiers::NONE;
    if mods & 1 != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if mods & 2 != 0 {
        m |= KeyModifiers::CONTROL;
    }
    if mods & 4 != 0 {
        m |= KeyModifiers::ALT;
    }
    with_engine(|e| e.key(code, m));
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_paste(
    env: *mut JNIEnv,
    _class: jclass,
    text: jstring,
) {
    let text = unsafe { read_string(env, text) };
    with_engine(|e| e.paste(text));
}

/// Size of the latest frame as (cols << 16) | rows, or 0 before the first frame.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_frameSize(
    _env: *mut JNIEnv,
    _class: jclass,
) -> jint {
    let mut size = 0;
    let mut cache = FRAME.lock().unwrap();
    let frame = cache.get_or_insert_with(Frame::default);
    with_engine(|e| {
        e.frame_into(frame);
    });
    if frame.seq > 0 {
        size = (i32::from(frame.cols) << 16) | i32::from(frame.rows);
    }
    size
}

/// Copies the latest frame into the arrays (sized cols*rows of `frameSize`). Returns the
/// frame number, or -1 if there is no newer frame than `last`, -2 if the arrays do not fit.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_frame(
    env: *mut JNIEnv,
    _class: jclass,
    chars: jintArray,
    fg: jintArray,
    bg: jintArray,
    flags: jbyteArray,
    last: jlong,
) -> jlong {
    let mut cache = FRAME.lock().unwrap();
    let frame = cache.get_or_insert_with(Frame::default);
    with_engine(|e| {
        e.frame_into(frame);
    });
    if frame.seq == 0 || frame.seq as jlong == last {
        return -1;
    }
    let n = frame.chars.len();
    unsafe {
        let len = ((**env).GetArrayLength.unwrap())(env, chars) as usize;
        if len != n {
            return -2;
        }
        let set_int = (**env).SetIntArrayRegion.unwrap();
        set_int(env, chars, 0, n as jsize, frame.chars.as_ptr().cast());
        set_int(env, fg, 0, n as jsize, frame.fg.as_ptr().cast());
        set_int(env, bg, 0, n as jsize, frame.bg.as_ptr().cast());
        ((**env).SetByteArrayRegion.unwrap())(
            env,
            flags,
            0,
            n as jsize,
            frame.flags.as_ptr().cast(),
        );
    }
    frame.seq as jlong
}

/// "title\u{1}artist\u{1}playing(0/1)\u{1}position_ms\u{1}duration_ms\u{1}loading(0/1)", or null when idle.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_nowPlaying(
    env: *mut JNIEnv,
    _class: jclass,
) -> jstring {
    let mut text = None;
    with_engine(|e| {
        let n = e.now_playing();
        if !n.title.is_empty() {
            text = Some(format!(
                "{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
                n.title,
                n.artist,
                u8::from(n.playing),
                n.position_ms,
                n.duration_ms,
                u8::from(n.loading)
            ));
        }
    });
    match text {
        Some(t) => unsafe { new_string(env, &t) },
        None => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_save(_env: *mut JNIEnv, _class: jclass) {
    with_engine(Engine::save);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_setPlaying(
    _env: *mut JNIEnv,
    _class: jclass,
    playing: jboolean,
) {
    with_engine(|e| e.set_playing(playing != 0));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_duck(
    _env: *mut JNIEnv,
    _class: jclass,
    gain: jfloat,
) {
    with_engine(|e| e.duck(gain));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_stop(_env: *mut JNIEnv, _class: jclass) {
    with_engine(Engine::stop);
}

/// Why the engine stopped ("quit" after q), or null while it runs.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_finished(
    env: *mut JNIEnv,
    _class: jclass,
) -> jstring {
    let mut reason = None;
    with_engine(|e| reason = e.finished());
    match reason {
        Some(r) => unsafe { new_string(env, &r) },
        None => std::ptr::null_mut(),
    }
}

/// Size of a character cell in pixels, so HD covers are rendered sharp.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_cellSize(
    _env: *mut JNIEnv,
    _class: jclass,
    width: jint,
    height: jint,
) {
    with_engine(|e| e.cell_size(width.clamp(1, 512) as u16, height.clamp(1, 512) as u16));
}

/// Whether the frame last copied by `frame` has a text field in focus (show the keyboard).
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_keyboard(
    _env: *mut JNIEnv,
    _class: jclass,
) -> u8 {
    let cache = FRAME.lock().unwrap();
    if cache.as_ref().is_some_and(|f| f.keyboard) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

/// HD images of the frame last copied by `frame`, 7 ints each: serial, col, row, cols, rows,
/// width and height in pixels. Returns how many were written.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_images(
    env: *mut JNIEnv,
    _class: jclass,
    meta: jintArray,
) -> jint {
    let cache = FRAME.lock().unwrap();
    let Some(frame) = cache.as_ref() else {
        return 0;
    };
    unsafe {
        let capacity = ((**env).GetArrayLength.unwrap())(env, meta) as usize / 7;
        let mut out = Vec::with_capacity(frame.images.len().min(capacity) * 7);
        for image in frame.images.iter().take(capacity) {
            out.extend_from_slice(&[
                image.serial as jint,
                jint::from(image.rect.x),
                jint::from(image.rect.y),
                jint::from(image.rect.width),
                jint::from(image.rect.height),
                image.width as jint,
                image.height as jint,
            ]);
        }
        ((**env).SetIntArrayRegion.unwrap())(env, meta, 0, out.len() as jsize, out.as_ptr());
        (out.len() / 7) as jint
    }
}

/// Premultiplied RGBA pixels of the image with this serial in the current frame, or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_imagePixels(
    env: *mut JNIEnv,
    _class: jclass,
    serial: jint,
) -> jbyteArray {
    let cache = FRAME.lock().unwrap();
    let Some(image) = cache
        .as_ref()
        .and_then(|f| f.images.iter().find(|i| i.serial as jint == serial))
    else {
        return std::ptr::null_mut();
    };
    let pixels = image.pixels();
    unsafe {
        let array = ((**env).NewByteArray.unwrap())(env, pixels.len() as jsize);
        if !array.is_null() {
            ((**env).SetByteArrayRegion.unwrap())(
                env,
                array,
                0,
                pixels.len() as jsize,
                pixels.as_ptr().cast(),
            );
        }
        array
    }
}

/// Reads a Java `String[]`.
unsafe fn read_strings(env: *mut JNIEnv, array: jni_sys::jobjectArray) -> Vec<String> {
    if array.is_null() {
        return Vec::new();
    }
    unsafe {
        let len = ((**env).GetArrayLength.unwrap())(env, array);
        (0..len)
            .map(|i| {
                let item = ((**env).GetObjectArrayElement.unwrap())(env, array, i);
                let text = read_string(env, item);
                ((**env).DeleteLocalRef.unwrap())(env, item);
                text
            })
            .collect()
    }
}

/// How to run the shipped yt-dlp: `paths` = [python, yt-dlp zipapp, quickjs],
/// `vars` = "NAME=value" entries of its environment.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_setYtDlp(
    env: *mut JNIEnv,
    _class: jclass,
    paths: jni_sys::jobjectArray,
    vars: jni_sys::jobjectArray,
) {
    let paths = unsafe { read_strings(env, paths) };
    let [python, script, quickjs] = paths.as_slice() else {
        return;
    };
    let vars = unsafe { read_strings(env, vars) }
        .into_iter()
        .filter_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect();
    set_yt_dlp(python.into(), script.into(), quickjs.into(), vars);
}

/// The sign-in page saved the account's cookies (Netscape cookies.txt) at `path`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_signIn(
    env: *mut JNIEnv,
    _class: jclass,
    path: jstring,
) {
    let path = unsafe { read_string(env, path) };
    with_engine(|e| e.sign_in(path.into()));
}

/// What the app's updater is doing, shown on the settings page.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_updateStatus(
    env: *mut JNIEnv,
    _class: jclass,
    status: jstring,
) {
    let status = unsafe { read_string(env, status) };
    with_engine(|e| e.update_status(status));
}

/// The chosen look ("terminal", "deck", …), empty until the player has read its settings.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_theme(
    env: *mut JNIEnv,
    _class: jclass,
) -> jstring {
    unsafe { new_string(env, &theme()) }
}

/// The app came to the screen or left it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_visible(
    _env: *mut JNIEnv,
    _class: jclass,
    visible: u8,
) {
    with_engine(|e| e.show(visible != 0));
}

/// A command of the themed screens, as JSON (src/skin.rs).
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_skinCommand(
    env: *mut JNIEnv,
    _class: jclass,
    json: jstring,
) {
    let json = unsafe { read_string(env, json) };
    with_engine(|e| e.command(json));
}

/// The parts of the themed screens that changed after revision `after`, as JSON, or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_skinSince(
    env: *mut JNIEnv,
    _class: jclass,
    after: jlong,
) -> jstring {
    let mut text = None;
    with_engine(|e| text = e.skin_since(after.max(0) as u64));
    match text {
        Some(text) => unsafe { new_string(env, &text) },
        None => std::ptr::null_mut(),
    }
}

/// Spectrum, waveform and stereo samples of this moment, one byte per character.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_skinSound(
    env: *mut JNIEnv,
    _class: jclass,
) -> jstring {
    let mut text = String::new();
    with_engine(|e| text = e.skin_sound().into_iter().map(char::from).collect());
    unsafe { new_string(env, &text) }
}

/// Cover of a listed track (id as text), JPEG or PNG, or null. Reads files: not for the UI thread.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_cover(
    env: *mut JNIEnv,
    _class: jclass,
    id: jstring,
    side: jint,
) -> jbyteArray {
    let id = unsafe { read_string(env, id) };
    let bytes =
        std::panic::catch_unwind(|| term_player::skin::cover(id.parse().ok()?, side.max(0) as u32));
    let Ok(Some(bytes)) = bytes else {
        return std::ptr::null_mut();
    };
    unsafe {
        let array = ((**env).NewByteArray.unwrap())(env, bytes.len() as jsize);
        if !array.is_null() {
            ((**env).SetByteArrayRegion.unwrap())(
                env,
                array,
                0,
                bytes.len() as jsize,
                bytes.as_ptr().cast(),
            );
        }
        array
    }
}

/// The auto-update setting: -1 not known yet, 0 off, 1 on.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sa1f3r_music_Native_autoUpdate(
    _env: *mut JNIEnv,
    _class: jclass,
) -> jint {
    auto_update()
}

/// What the player asks the app to do ("sign-in", "update", "update-auto"), or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_sa1f3r_music_Native_request(
    env: *mut JNIEnv,
    _class: jclass,
) -> jstring {
    match take_request() {
        Some(request) => unsafe { new_string(env, request) },
        None => std::ptr::null_mut(),
    }
}
