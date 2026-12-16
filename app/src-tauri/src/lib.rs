//! Tauri shell: exposes the nevar service to the UI as commands and events.

mod overlay;

use std::{str::FromStr, sync::Arc};

use nevar_core::{
    activity,
    EndpointId,
    hotkeys::Hotkeys,
    files::{self, FileHash},
    rooms::RoomId,
    screen,
    service::{AppState, CallStatsView, Event, FileSource, MessageView, MicTestView, RoomLineView, ScreenAudio, Service},
    store::Settings,
};
use serde::Serialize;
use tauri_plugin_dialog::DialogExt;
use tauri::{
    AppHandle, Emitter, Manager, State, WindowEvent,
    ipc::{Channel, InvokeResponseBody},
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

/// Commands return errors as plain text for the UI to show.
type CmdResult<T = ()> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

fn parse_id(id: &str) -> CmdResult<EndpointId> {
    EndpointId::from_str(id).map_err(|_| "invalid ID".to_string())
}

/// Room IDs travel as strings: they don't fit in a JavaScript number.
fn parse_room(room: &str) -> CmdResult<RoomId> {
    room.parse().map_err(|_| "invalid room".to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Devices {
    inputs: Vec<String>,
    outputs: Vec<String>,
    default_input: Option<String>,
    default_output: Option<String>,
}

#[tauri::command]
fn get_state(service: State<Service>) -> AppState {
    service.state()
}

#[tauri::command]
fn get_call_stats(service: State<Service>) -> Option<CallStatsView> {
    service.call_stats()
}

#[tauri::command]
fn list_devices(service: State<Service>) -> CmdResult<Devices> {
    let d = service.devices().map_err(err)?;
    Ok(Devices {
        inputs: d.inputs,
        outputs: d.outputs,
        default_input: d.default_input,
        default_output: d.default_output,
    })
}

#[tauri::command]
fn set_name(service: State<Service>, name: String) -> CmdResult {
    service.set_name(&name).map_err(err)
}

// Commands that may open audio devices run async, i.e. on the runtime's worker threads
// rather than the window thread, which Windows audio (COM) doesn't like.

#[tauri::command]
async fn set_settings(app: AppHandle, service: State<'_, Service>, settings: Settings) -> CmdResult {
    app.state::<activity::Watcher>().set_enabled(settings.show_playing);
    service.set_settings(settings);
    apply_shortcuts(&app);
    overlay::sync(&app);
    Ok(())
}

#[derive(Serialize)]
struct MusicApp {
    pid: u32,
    name: String,
    /// Playing right now.
    active: bool,
}

/// Apps making sound, which could be shared into the call.
#[tauri::command]
async fn music_apps(service: State<'_, Service>) -> CmdResult<Vec<MusicApp>> {
    let apps = service.music_apps().map_err(err)?;
    Ok(apps.into_iter().map(|a| MusicApp { pid: a.pid, name: a.name, active: a.active }).collect())
}

/// Shares one app's sound with everyone in the call.
#[tauri::command]
async fn share_app(service: State<'_, Service>, pid: u32) -> CmdResult {
    service.share_app(pid).map_err(err)
}

#[tauri::command]
fn stop_sharing(service: State<Service>) {
    service.stop_sharing();
}

// ----- screen sharing -----

/// Screens and windows that can be shared.
#[tauri::command]
async fn screen_sources(service: State<'_, Service>) -> CmdResult<Vec<screen::sources::Source>> {
    Ok(service.screen_sources())
}

/// Which sound goes along: "none", "window" (the shared window's app) or "app" with `pid`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum AudioChoice {
    None,
    Window,
    App { pid: u32 },
}

#[tauri::command]
async fn share_screen(
    service: State<'_, Service>,
    source: String,
    quality: screen::sharer::Quality,
    audio: AudioChoice,
) -> CmdResult {
    let audio = match audio {
        AudioChoice::None => ScreenAudio::None,
        AudioChoice::Window => ScreenAudio::Window,
        AudioChoice::App { pid } => ScreenAudio::App(pid),
    };
    service.share_screen(&source, quality, audio).map_err(err)
}

#[tauri::command]
fn set_screen_quality(service: State<Service>, quality: screen::sharer::Quality) {
    service.set_screen_quality(quality);
}

#[tauri::command]
fn stop_screen(service: State<Service>) {
    service.stop_screen();
}

#[tauri::command]
fn watch_screen(service: State<Service>, id: String, on: bool) -> CmdResult {
    service.watch_screen(&parse_id(&id)?, on);
    Ok(())
}

/// Hands frames of the screen we watch to the page's player, as raw bytes: the wire
/// header (18 bytes, see `screen::wire`) then the H.264 data. A new channel replaces the old.
#[tauri::command]
fn video_channel(service: State<Service>, channel: Channel<InvokeResponseBody>) {
    service.set_video_sink(Some(Arc::new(move |_, frame: screen::wire::VideoFrame| {
        let mut bytes = Vec::with_capacity(screen::wire::HEADER_LEN + frame.data.len());
        bytes.extend_from_slice(&frame.header());
        bytes.extend_from_slice(&frame.data);
        let _ = channel.send(InvokeResponseBody::Raw(bytes));
    })));
}

/// Stops shortcuts from firing while the user presses keys to pick a new one.
#[tauri::command]
fn pause_shortcuts(hotkeys: State<Hotkeys<Shortcut>>, paused: bool) {
    hotkeys.pause(paused);
}

/// The overlay page saying whether it has anything to show right now.
#[tauri::command]
fn overlay_has_content(app: AppHandle, has: bool) {
    overlay::set_has_content(&app, has);
}

/// Whether the overlay window is showing the quick menu (rather than the corner panel).
#[tauri::command]
fn overlay_menu_open(app: AppHandle) -> bool {
    overlay::menu_open(&app)
}

#[tauri::command]
fn close_quick_menu(app: AppHandle) {
    overlay::close_menu(&app);
}

/// Opens the main window, e.g. from the quick menu.
#[tauri::command]
fn open_main(app: AppHandle) {
    overlay::close_menu(&app);
    show_main(&app);
}

#[tauri::command]
fn set_muted(service: State<Service>, muted: bool) {
    service.set_muted(muted);
}

#[tauri::command]
fn set_deafened(service: State<Service>, deafened: bool) {
    service.set_deafened(deafened);
}

#[tauri::command]
fn add_friend(service: State<Service>, code: String) -> CmdResult {
    service.add_friend(&code).map_err(err)
}

#[tauri::command]
fn accept_request(service: State<Service>, id: String) -> CmdResult {
    service.accept_request(&parse_id(&id)?).map_err(err)
}

#[tauri::command]
fn decline_request(service: State<Service>, id: String) -> CmdResult {
    service.decline_request(&parse_id(&id)?).map_err(err)
}

#[tauri::command]
fn remove_contact(service: State<Service>, id: String) -> CmdResult {
    service.remove_contact(&parse_id(&id)?);
    Ok(())
}

#[tauri::command]
fn start_call(service: State<Service>, id: String) -> CmdResult {
    service.call(&parse_id(&id)?).map_err(err)
}

#[tauri::command]
fn remove_from_call(service: State<Service>, id: String) -> CmdResult {
    service.remove_from_call(&parse_id(&id)?).map_err(err)
}

#[tauri::command]
fn silence(service: State<Service>, id: String, on: bool) -> CmdResult {
    service.silence(&parse_id(&id)?, on).map_err(err)
}

#[tauri::command]
async fn accept_call(service: State<'_, Service>) -> CmdResult {
    service.accept_call().map_err(err)
}

#[tauri::command]
fn decline_call(service: State<Service>) {
    service.decline_call();
}

#[tauri::command]
fn hang_up(service: State<Service>) {
    service.hang_up();
}

#[tauri::command]
fn set_volume(service: State<Service>, id: String, volume: f32) -> CmdResult {
    service.set_volume(&parse_id(&id)?, volume);
    Ok(())
}

#[tauri::command]
fn create_room(service: State<Service>, name: String, invite: Vec<String>) -> CmdResult<String> {
    let invite = invite.iter().map(|id| parse_id(id)).collect::<CmdResult<Vec<_>>>()?;
    service.create_room(&name, &invite).map(|room| room.to_string()).map_err(err)
}

#[tauri::command]
fn invite_to_room(service: State<Service>, room: String, id: String) -> CmdResult {
    service.invite_to_room(parse_room(&room)?, &parse_id(&id)?).map_err(err)
}

#[tauri::command]
fn answer_room_invite(service: State<Service>, room: String, accept: bool) -> CmdResult {
    service.answer_room_invite(parse_room(&room)?, accept).map_err(err)
}

#[tauri::command]
fn remove_from_room(service: State<Service>, room: String, id: String) -> CmdResult {
    service.remove_from_room(parse_room(&room)?, &parse_id(&id)?).map_err(err)
}

#[tauri::command]
fn set_moderator(service: State<Service>, room: String, id: String, on: bool) -> CmdResult {
    service.set_moderator(parse_room(&room)?, &parse_id(&id)?, on).map_err(err)
}

#[tauri::command]
fn rename_room(service: State<Service>, room: String, name: String) -> CmdResult {
    service.rename_room(parse_room(&room)?, &name).map_err(err)
}

#[tauri::command]
fn leave_room(service: State<Service>, room: String) -> CmdResult {
    service.leave_room(parse_room(&room)?).map_err(err)
}

#[tauri::command]
fn delete_room(service: State<Service>, room: String) -> CmdResult {
    service.delete_room(parse_room(&room)?).map_err(err)
}

/// Async: someone may already be there, which opens the mic and speakers.
#[tauri::command]
async fn join_room(service: State<'_, Service>, room: String) -> CmdResult {
    service.join_room(parse_room(&room)?).map_err(err)
}

#[tauri::command]
fn set_room_notify(service: State<Service>, room: String, on: bool) -> CmdResult {
    service.set_room_notify(parse_room(&room)?, on);
    Ok(())
}

#[tauri::command]
fn send_room_message(service: State<Service>, room: String, text: String) -> CmdResult {
    service.send_room_message(parse_room(&room)?, &text).map_err(err)
}

#[tauri::command]
fn get_room_messages(service: State<Service>, room: String) -> CmdResult<Vec<RoomLineView>> {
    Ok(service.room_messages(parse_room(&room)?))
}

#[tauri::command]
fn mark_room_read(service: State<Service>, room: String) -> CmdResult {
    service.mark_room_read(parse_room(&room)?);
    Ok(())
}

/// A file someone named by its hash in a chat.
fn parse_hash(hash: &str) -> CmdResult<FileHash> {
    files::parse_hex(hash).ok_or_else(|| "invalid file".to_string())
}

/// Opens Windows' file picker; empty if the user closed it.
#[tauri::command]
async fn pick_files(app: AppHandle) -> CmdResult<Vec<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_title("Dosya gönder").pick_files(move |picked| {
        let _ = tx.send(picked);
    });
    let picked = rx.await.map_err(|_| "picker closed".to_string())?;
    Ok(picked
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect())
}

/// Sends files from disk to a friend (`to`) or into a room (`room`), text with the first.
#[tauri::command]
async fn send_files(
    service: State<'_, Service>,
    to: Option<String>,
    room: Option<String>,
    paths: Vec<String>,
    text: String,
) -> CmdResult {
    for (i, path) in paths.into_iter().enumerate() {
        let source = FileSource::Path(path.into());
        let text = if i == 0 { text.as_str() } else { "" };
        send_one(&service, to.as_deref(), room.as_deref(), source, text).await?;
    }
    Ok(())
}

/// Sends bytes pasted into the chat (a screenshot, usually). The bytes are the request
/// body; where to and the file name come as headers, since JSON would bloat them.
#[tauri::command]
async fn send_pasted(service: State<'_, Service>, request: tauri::ipc::Request<'_>) -> CmdResult {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("no file in the request".into()) };
    let header = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let name = header("x-name").unwrap_or_else(|| "ekran.png".into());
    let source = FileSource::Bytes { name, bytes: bytes.clone() };
    send_one(&service, header("x-to").as_deref(), header("x-room").as_deref(), source, "").await
}

async fn send_one(service: &Service, to: Option<&str>, room: Option<&str>, source: FileSource, text: &str) -> CmdResult {
    match (to, room) {
        (Some(to), _) => service.send_file(&parse_id(to)?, source, text).await.map_err(err),
        (None, Some(room)) => service.send_room_file(parse_room(room)?, source, text).await.map_err(err),
        (None, None) => Err("nowhere to send it".into()),
    }
}

#[tauri::command]
fn download_file(service: State<Service>, hash: String) -> CmdResult {
    service.download_file(&parse_hash(&hash)?).map_err(err)
}

/// Opens a file with whatever Windows opens that kind of file with.
#[tauri::command]
fn open_file(service: State<Service>, hash: String) -> CmdResult {
    let path = service.file_path(&parse_hash(&hash)?).ok_or("that file isn't here yet")?;
    std::process::Command::new("explorer").arg(path).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// Shows a file selected in an Explorer window.
#[tauri::command]
fn reveal_file(service: State<Service>, hash: String) -> CmdResult {
    let path = service.file_path(&parse_hash(&hash)?).ok_or("that file isn't here yet")?;
    let mut explorer = std::process::Command::new("explorer");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        explorer.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    explorer.spawn().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn send_message(service: State<Service>, id: String, text: String) -> CmdResult {
    service.send_message(&parse_id(&id)?, &text).map_err(err)
}

#[tauri::command]
fn get_messages(service: State<Service>, id: String) -> CmdResult<Vec<MessageView>> {
    Ok(service.messages(&parse_id(&id)?))
}

#[tauri::command]
fn mark_read(service: State<Service>, id: String) -> CmdResult {
    service.mark_read(&parse_id(&id)?);
    Ok(())
}

#[tauri::command]
async fn start_mic_test(service: State<'_, Service>) -> CmdResult {
    service.start_mic_test().map_err(err)
}

#[tauri::command]
fn stop_mic_test(service: State<Service>) {
    service.stop_mic_test();
}

#[tauri::command]
fn get_mic_test(service: State<Service>) -> Option<MicTestView> {
    service.mic_test()
}

/// Brings the window back from the tray (or from behind other windows).
fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// The tray icon keeps nevar reachable while its window is closed: click to open,
/// right-click for the menu with the real quit.
fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "nevar'ı aç", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("nevar")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// What the global shortcuts do.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum Shortcut {
    QuickMenu,
    ToggleMute,
    ToggleDeafen,
    ToggleOverlay,
}

/// Told to the UI after a shortcut changed something, so it can click and show it.
#[derive(Clone, Serialize)]
struct ShortcutUsed {
    shortcut: Shortcut,
    /// The new state: muted, deafened, overlay on.
    on: bool,
}

fn on_shortcut(app: &AppHandle, shortcut: Shortcut) {
    let service = app.state::<Service>();
    let on = match shortcut {
        Shortcut::QuickMenu => {
            overlay::toggle_menu(app);
            return;
        }
        Shortcut::ToggleMute => {
            let muted = !service.muted();
            service.set_muted(muted);
            muted
        }
        Shortcut::ToggleDeafen => {
            let deafened = !service.deafened();
            service.set_deafened(deafened);
            deafened
        }
        Shortcut::ToggleOverlay => {
            let mut settings = service.settings();
            settings.overlay.enabled = !settings.overlay.enabled;
            let on = settings.overlay.enabled;
            service.set_settings(settings);
            overlay::sync(app);
            on
        }
    };
    let _ = app.emit("shortcut", ShortcutUsed { shortcut, on });
}

/// Hands the saved shortcuts to the key watcher.
fn apply_shortcuts(app: &AppHandle) {
    let s = app.state::<Service>().settings().shortcuts;
    let bindings = [
        (Shortcut::QuickMenu, s.quick_menu),
        (Shortcut::ToggleMute, s.toggle_mute),
        (Shortcut::ToggleDeafen, s.toggle_deafen),
        (Shortcut::ToggleOverlay, s.toggle_overlay),
    ];
    let bindings = bindings.into_iter().filter_map(|(action, key)| Some((action, key?))).collect();
    app.state::<Hotkeys<Shortcut>>().set(bindings);
}

fn forward_event(app: &AppHandle, event: Event) {
    match event {
        Event::StateChanged => {
            let _ = app.emit("state-changed", ());
        }
        Event::Notice(notice) => {
            let _ = app.emit("notice", notice);
        }
    }
}

/// Logs go to `nevar.log` next to the app's data, so a friend with a problem can send it over.
/// Debug builds also log to the terminal.
fn init_logging() {
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};

    const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,nevar_core=info,nevar=info".into());

    // Same folder Tauri uses for app data (%APPDATA%\<identifier>); setup hasn't run yet.
    let file = std::env::var_os("APPDATA").and_then(|appdata| {
        let dir = std::path::PathBuf::from(appdata).join("chat.nevar.app");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("nevar.log");
        let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES);
        std::fs::OpenOptions::new()
            .create(true)
            .append(!too_big)
            .write(true)
            .truncate(too_big)
            .open(path)
            .ok()
    });

    let file_layer = file.map(|f| fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(f)));
    let stderr_layer = cfg!(debug_assertions).then(fmt::layer);
    tracing_subscriber::registry().with(filter).with(file_layer).with(stderr_layer).init();

    // Without a console a panic would vanish; put it in the log with a backtrace.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("crash: {info}
{}", std::backtrace::Backtrace::force_capture());
        default_hook(info);
    }));
    tracing::info!("nevar {} starting", env!("CARGO_PKG_VERSION"));
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    init_logging();

    tauri::Builder::default()
        // A second copy would fight the first over the same identity: focus the first instead.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        // Closing the window keeps nevar running in the tray, so friends can still reach you.
        // Quitting is in the tray menu.
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            WindowEvent::Focused(focused) if window.label() == overlay::LABEL => {
                overlay::on_focus(window.app_handle(), *focused);
            }
            _ => {}
        })
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let handle = app.handle().clone();
            let service = tauri::async_runtime::block_on(Service::start(&data_dir, move |e| {
                forward_event(&handle, e)
            }))?;
            // Shared files show in the chat straight from their folder.
            app.asset_protocol_scope().allow_directory(service.files_dir(), true)?;
            // Looks for games only while friends are to see them.
            let playing = service.clone();
            app.manage(activity::Watcher::start(service.settings().show_playing, move |game| {
                playing.set_playing(game)
            }));
            app.manage(service);
            app.manage(overlay::Overlay::default());
            let handle = app.handle().clone();
            app.manage(Hotkeys::start(move |shortcut| on_shortcut(&handle, shortcut)));
            apply_shortcuts(app.handle());
            overlay::sync(app.handle());
            build_tray(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            get_call_stats,
            list_devices,
            set_name,
            set_settings,
            set_muted,
            set_deafened,
            add_friend,
            accept_request,
            decline_request,
            remove_contact,
            start_call,
            accept_call,
            decline_call,
            hang_up,
            remove_from_call,
            silence,
            set_volume,
            send_message,
            get_messages,
            mark_read,
            start_mic_test,
            stop_mic_test,
            get_mic_test,
            pause_shortcuts,
            music_apps,
            share_app,
            stop_sharing,
            screen_sources,
            share_screen,
            set_screen_quality,
            stop_screen,
            watch_screen,
            video_channel,
            overlay_has_content,
            overlay_menu_open,
            close_quick_menu,
            open_main,
            create_room,
            invite_to_room,
            answer_room_invite,
            remove_from_room,
            set_moderator,
            rename_room,
            leave_room,
            delete_room,
            join_room,
            set_room_notify,
            send_room_message,
            get_room_messages,
            mark_room_read,
            pick_files,
            send_files,
            send_pasted,
            download_file,
            open_file,
            reveal_file,
        ])
        .build(tauri::generate_context!())
        .expect("error while building nevar")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                let service = app.state::<Service>().inner().clone();
                tauri::async_runtime::block_on(service.shutdown());
            }
        });
}
