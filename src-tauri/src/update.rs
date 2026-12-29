//! Finds, downloads and installs new releases from GitHub.
//!
//! An update is only installed after the user agrees to restart, so it can never
//! interrupt a dictation. Tauri checks the download against the public key in
//! `tauri.conf.json` before it is used.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::UpdaterExt;

/// Only one check may run at a time, otherwise two "Restart" windows can appear.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Look for an update in the background. `asked` is true when the user started
/// it, which also reports "nothing new" and errors instead of staying quiet.
pub fn start(app: AppHandle, asked: bool) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if let Err(e) = offer_update(&app, asked).await {
            eprintln!("[whimpr] update failed: {e}");
            if asked {
                app.dialog()
                    .message(format!("The update did not work.\n\n{e}"))
                    .title("WhimprFlow")
                    .kind(MessageDialogKind::Error)
                    .blocking_show();
            }
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

async fn offer_update(app: &AppHandle, asked: bool) -> tauri_plugin_updater::Result<()> {
    let Some(update) = app.updater()?.check().await? else {
        if asked {
            app.dialog()
                .message("WhimprFlow is up to date.")
                .title("WhimprFlow")
                .blocking_show();
        }
        return Ok(());
    };

    eprintln!("[whimpr] downloading update {}", update.version);
    let bytes = update.download(|_, _| {}, || {}).await?;

    let restart = app
        .dialog()
        .message(format!(
            "WhimprFlow {} is ready to install. It needs a restart.",
            update.version
        ))
        .title("Update ready")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Restart".to_string(),
            "Later".to_string(),
        ))
        .blocking_show();
    if restart {
        update.install(bytes)?;
        app.restart();
    }
    Ok(())
}

/// The "Check now" button in Settings. Returns whether there is an update, and
/// starts downloading it if so.
#[tauri::command]
pub async fn check_for_updates(app: AppHandle) -> Result<bool, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let found = updater.check().await.map_err(|e| e.to_string())?.is_some();
    if found {
        start(app, true);
    }
    Ok(found)
}
