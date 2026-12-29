//! Preferences: the sync folder (on or off, and where), starting at login, the tray icon, and the account.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::Ui;
use crate::store;

/// After the first sign-in: offer the sync folder once.
pub fn offer_sync(ui: &Rc<Ui>) {
    let folder = store::prefs().folder;
    let dialog = adw::AlertDialog::new(
        Some("Keep a folder in sync?"),
        Some(&format!(
            "Drive can keep {} the same as My files. Files you put there are encrypted on this computer and uploaded; changes made elsewhere come down.",
            folder.display()
        )),
    );
    dialog.add_responses(&[("no", "Not Now"), ("yes", "Turn On Sync")]);
    dialog.set_response_appearance("yes", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("yes"));
    dialog.set_close_response("no");
    let ui2 = ui.clone();
    dialog.connect_response(None, move |_, r| {
        if r == "yes" {
            let mut p = store::prefs();
            p.sync = true;
            store::save_prefs(&p);
            ui2.apply_sync();
        }
    });
    dialog.present(Some(&ui.window));
}

pub fn show(ui: &Rc<Ui>) {
    let Some(drive) = ui.drive.borrow().clone() else { return };
    let p = store::prefs();
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Preferences");

    let general = adw::PreferencesPage::builder().title("General").icon_name("emblem-system-symbolic").build();
    let sync = adw::PreferencesGroup::builder()
        .title("Sync folder")
        .description("A folder on this computer kept the same as My files. Files are encrypted here before they're uploaded.")
        .build();
    let on = adw::SwitchRow::builder().title("Sync My files").active(p.sync).build();
    let folder = adw::ActionRow::builder().title("Folder").subtitle(p.folder.display().to_string()).activatable(true).build();
    let choose = gtk::Button::builder().label("Change…").valign(gtk::Align::Center).build();
    folder.add_suffix(&choose);
    let open = gtk::Button::builder().icon_name("folder-open-symbolic").tooltip_text("Open the folder").css_classes(["flat"]).valign(gtk::Align::Center).build();
    folder.add_suffix(&open);
    let login = adw::SwitchRow::builder().title("Start when you sign in").subtitle("In the background, so the folder stays in sync").active(p.at_login).build();
    sync.add(&on);
    sync.add(&folder);
    sync.add(&login);
    general.add(&sync);

    let look = adw::PreferencesGroup::builder().title("Tray").build();
    let tray = adw::SwitchRow::builder()
        .title("Show in the tray")
        .subtitle("Closing the window leaves Drive syncing there. GNOME needs the AppIndicator extension.")
        .active(p.tray)
        .build();
    look.add(&tray);
    general.add(&look);
    dialog.add(&general);

    {
        let ui = ui.clone();
        on.connect_active_notify(move |row| {
            let mut p = store::prefs();
            p.sync = row.is_active();
            store::save_prefs(&p);
            ui.apply_sync();
        });
    }
    {
        let ui = ui.clone();
        login.connect_active_notify(move |row| {
            let mut p = store::prefs();
            p.at_login = row.is_active();
            store::save_prefs(&p);
            let _ = &ui;
        });
    }
    {
        let ui = ui.clone();
        tray.connect_active_notify(move |row| {
            let mut p = store::prefs();
            p.tray = row.is_active();
            store::save_prefs(&p);
            crate::tray::apply(&ui);
        });
    }
    {
        let ui = ui.clone();
        open.connect_clicked(move |_| ui.open_sync_folder());
    }
    {
        let (ui, folder_row, dialog) = (ui.clone(), folder.clone(), dialog.clone());
        choose.connect_clicked(move |_| {
            let pick = gtk::FileDialog::builder().title("Choose the Sync Folder").modal(true).initial_folder(&gio::File::for_path(store::prefs().folder)).build();
            let (ui, folder_row) = (ui.clone(), folder_row.clone());
            pick.select_folder(dialog.root().and_downcast_ref::<gtk::Window>(), None::<&gio::Cancellable>, move |result| {
                let Ok(file) = result else { return };
                let Some(path) = file.path() else { return };
                let mut p = store::prefs();
                if p.folder == path {
                    return;
                }
                p.folder = path.clone();
                store::save_prefs(&p);
                // A new folder starts afresh: what's in it and My files are brought together
                let _ = std::fs::remove_file(store::sync_state());
                folder_row.set_subtitle(&path.display().to_string());
                ui.apply_sync();
            });
        });
    }

    // Account
    let account = adw::PreferencesPage::builder().title("Account").icon_name("avatar-default-symbolic").build();
    let who = adw::PreferencesGroup::new();
    let name = adw::ActionRow::builder().title(drive.account.name()).build();
    if let Some(address) = drive.account.addresses.first().filter(|a| **a != drive.account.name()) {
        name.set_subtitle(address);
    }
    name.add_prefix(&gtk::Image::builder().icon_name(crate::APP_ID).pixel_size(40).build());
    who.add(&name);
    account.add(&who);
    let storage = adw::PreferencesGroup::builder().title("Storage").build();
    let used = adw::ActionRow::builder().title("Used").build();
    let plan = adw::ActionRow::builder().title("Plan").visible(false).build();
    storage.add(&used);
    storage.add(&plan);
    account.add(&storage);
    {
        let c = drive.client.clone();
        let (used, plan) = (used.clone(), plan.clone());
        glib::spawn_future_local(async move {
            if let Ok(Ok(s)) = gio::spawn_blocking(move || c.storage()).await {
                used.set_subtitle(&format!("{} of {}", glib::format_size(s.used.max(0) as u64), glib::format_size(s.limit.max(0) as u64)));
                if let Some(p) = s.plan {
                    plan.set_subtitle(&p);
                    plan.set_visible(true);
                }
            }
        });
    }
    let out = adw::PreferencesGroup::new();
    let sign_out = gtk::Button::builder().label("Sign Out…").css_classes(["pill", "destructive-action"]).halign(gtk::Align::Center).build();
    out.add(&sign_out);
    account.add(&out);
    dialog.add(&account);
    {
        let (ui, dialog2) = (ui.clone(), dialog.clone());
        sign_out.connect_clicked(move |_| {
            let confirm = adw::AlertDialog::new(
                Some("Sign out of Drive on this computer?"),
                Some("Sync stops and your keys leave this computer. The files in the sync folder stay where they are, and your files stay in your drive."),
            );
            confirm.add_responses(&[("cancel", "Cancel"), ("out", "Sign Out")]);
            confirm.set_response_appearance("out", adw::ResponseAppearance::Destructive);
            confirm.set_close_response("cancel");
            let (ui2, dialog3) = (ui.clone(), dialog2.clone());
            confirm.connect_response(None, move |_, r| {
                if r == "out" {
                    dialog3.close();
                    ui2.sign_out();
                }
            });
            confirm.present(Some(&ui.window));
        });
    }
    dialog.present(Some(&ui.window));
}
