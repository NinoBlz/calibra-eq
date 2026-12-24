#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod controller;

use calibra_audio::{AudioSettings, DeviceInfo};
use calibra_core::target::{Curve, TargetCurve};
use calibra_device::OutputInfo;
use calibra_engine::{Impulse, Proposal, SequenceOptions};
use controller::{ConsoleKind, Controller, State as AppState};
use tauri::{Manager, State};

type Ctl<'a> = State<'a, Controller>;

#[tauri::command(async)]
fn list_devices() -> Result<Vec<DeviceInfo>, String> {
    calibra_audio::list_devices().map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn start(ctl: Ctl, settings: Option<AudioSettings>) -> Result<(), String> {
    ctl.start(settings)
}

#[tauri::command(async)]
fn stop(ctl: Ctl) {
    ctl.stop()
}

#[tauri::command(async)]
fn state(ctl: Ctl) -> AppState {
    ctl.state()
}

#[tauri::command]
fn set_level(ctl: Ctl, db: f32) {
    ctl.set_level_db(db)
}

#[tauri::command(async)]
fn find_delay(ctl: Ctl) -> Result<f32, String> {
    ctl.invalidate();
    ctl.clear_error();
    ctl.session()
        .find_delay()
        .ok_or_else(|| "Délai introuvable : le micro reçoit-il le signal ?".into())
}

#[tauri::command(async)]
fn reset_average(ctl: Ctl) {
    ctl.invalidate();
    ctl.session().reset_average()
}

#[tauri::command(async)]
fn store_position(ctl: Ctl) -> Result<(), String> {
    ctl.invalidate();
    ctl.session()
        .store_position()
        .then_some(())
        .ok_or_else(|| "Attendez que les courbes apparaissent.".into())
}

#[tauri::command(async)]
fn clear_positions(ctl: Ctl) {
    ctl.invalidate();
    ctl.session().clear_positions()
}

#[tauri::command(async)]
fn set_target(
    ctl: Ctl,
    name: String,
    text: Option<String>,
    bass_db: f32,
    treble_db: f32,
) -> Result<(), String> {
    ctl.invalidate();
    let target = match name.as_str() {
        "flat" => TargetCurve::Flat,
        "house" => TargetCurve::House,
        "concert" => TargetCurve::concert(bass_db, treble_db),
        "smpte-x" | "ebu-3276" | "itu-1116" => {
            TargetCurve::standard(&name).ok_or("Norme inconnue.")?
        }
        _ => TargetCurve::Custom(
            text.as_deref()
                .and_then(Curve::parse)
                .ok_or("Fichier de courbe illisible (fréquence et dB par ligne).")?,
        ),
    };
    ctl.session().set_target(target);
    Ok(())
}

#[tauri::command(async)]
fn set_calibration(ctl: Ctl, text: Option<String>) -> Result<(), String> {
    ctl.invalidate();
    let curve = match text {
        Some(t) => Some(Curve::parse(&t).ok_or("Fichier de calibration illisible.")?),
        None => None,
    };
    ctl.session().set_mic_calibration(curve);
    Ok(())
}

#[tauri::command(async)]
fn set_smoothing(ctl: Ctl, fraction: usize) {
    ctl.session().set_smoothing(fraction)
}

#[tauri::command(async)]
fn propose(ctl: Ctl) -> Result<Proposal, String> {
    ctl.propose()
}

#[tauri::command(async)]
fn discover_consoles(kind: ConsoleKind) -> Result<Vec<(String, String)>, String> {
    Controller::discover(kind)
}

#[tauri::command(async)]
fn console_connect(
    ctl: Ctl,
    kind: ConsoleKind,
    address: String,
) -> Result<Vec<OutputInfo>, String> {
    ctl.console_connect(kind, &address)
}

#[tauri::command(async)]
fn console_select(ctl: Ctl, output: String) -> Result<(), String> {
    ctl.console_select(&output)
}

#[tauri::command(async)]
fn console_disconnect(ctl: Ctl) {
    ctl.disconnect()
}

#[tauri::command(async)]
fn apply(ctl: Ctl) -> Result<(), String> {
    ctl.apply()
}

#[tauri::command(async)]
fn restore(ctl: Ctl) -> Result<(), String> {
    ctl.restore()
}

#[tauri::command(async)]
fn start_auto(ctl: Ctl) -> Result<(), String> {
    ctl.start_auto()
}

#[tauri::command(async)]
fn stop_auto(ctl: Ctl) {
    ctl.stop_auto()
}

#[tauri::command(async)]
fn capture_trace(ctl: Ctl, name: String) -> Result<(), String> {
    ctl.capture_trace(&name)
}

#[tauri::command(async)]
fn remove_trace(ctl: Ctl, id: u32) -> Result<(), String> {
    ctl.remove_trace(id)
}

#[tauri::command(async)]
fn show_trace(ctl: Ctl, id: u32, visible: bool) -> Result<(), String> {
    ctl.show_trace(id, visible)
}

#[tauri::command(async)]
fn impulse(ctl: Ctl) -> Option<Impulse> {
    ctl.session().impulse()
}

#[tauri::command]
fn set_tracking(ctl: Ctl, on: bool) {
    ctl.set_tracking(on)
}

#[tauri::command(async)]
fn set_muted(ctl: Ctl, on: bool) {
    ctl.set_muted(on)
}

#[tauri::command(async)]
fn reset_leq(ctl: Ctl) {
    ctl.reset_leq()
}

#[tauri::command(async)]
fn calibrate_spl(ctl: Ctl, reference: f32) -> Result<(), String> {
    ctl.calibrate_spl(reference)
}

#[tauri::command(async)]
fn align_select(ctl: Ctl, output: String) -> Result<(), String> {
    ctl.align_select(&output)
}

#[tauri::command(async)]
fn align_reference(ctl: Ctl) -> Result<(), String> {
    ctl.align_reference()
}

#[tauri::command(async)]
fn align_target(ctl: Ctl) -> Result<(), String> {
    ctl.align_target()
}

#[tauri::command(async)]
fn align_apply(ctl: Ctl) -> Result<(), String> {
    ctl.align_apply()
}

#[tauri::command(async)]
fn align_restore(ctl: Ctl) -> Result<(), String> {
    ctl.align_restore()
}

#[tauri::command(async)]
fn start_sequence(
    ctl: Ctl,
    outputs: Vec<String>,
    eq: bool,
    delay: bool,
    polarity: bool,
    positions: usize,
) -> Result<(), String> {
    let options = SequenceOptions {
        eq,
        delay,
        polarity,
        positions,
    };
    ctl.start_sequence(&outputs, options)
}

#[tauri::command(async)]
fn sequence_mic_moved(ctl: Ctl) -> Result<(), String> {
    ctl.sequence_mic_moved()
}

#[tauri::command(async)]
fn sequence_revert(ctl: Ctl) -> Result<(), String> {
    ctl.sequence_revert()
}

#[tauri::command(async)]
fn sequence_close(ctl: Ctl) -> Result<(), String> {
    ctl.sequence_close()
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let backups = app.path().app_data_dir()?.join("sauvegardes");
            app.manage(Controller::new(backups));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            start,
            stop,
            state,
            set_level,
            find_delay,
            reset_average,
            store_position,
            clear_positions,
            set_target,
            set_calibration,
            set_smoothing,
            propose,
            discover_consoles,
            console_connect,
            console_select,
            console_disconnect,
            apply,
            restore,
            start_auto,
            stop_auto,
            capture_trace,
            remove_trace,
            show_trace,
            impulse,
            set_tracking,
            set_muted,
            reset_leq,
            calibrate_spl,
            align_select,
            align_reference,
            align_target,
            align_apply,
            align_restore,
            start_sequence,
            sequence_mic_moved,
            sequence_revert,
            sequence_close
        ])
        .build(tauri::generate_context!())
        .expect("impossible de démarrer l'application")
        .run(|app, event| {
            // quitting mid-sequence must not leave outputs muted
            if let tauri::RunEvent::Exit = event {
                app.state::<Controller>().stop();
            }
        });
}
