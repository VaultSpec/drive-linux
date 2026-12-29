//! VaultSpec Drive for Linux: GTK 4 and libadwaita on the shared Drive core. A window for the drive, a folder on
//! this computer kept in sync with My files, and a tray icon while it runs in the background.

mod cloud;
mod files;
mod prefs;
mod session;
mod signin;
mod store;
mod syncer;
mod tray;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::cloud::Cloud;
use crate::session::{Drive, OpenError};
use crate::syncer::{Status, Syncer};

pub const APP_ID: &str = "me.vaultspec.Drive";

pub struct Ui {
    pub app: adw::Application,
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    pub cloud: Cloud,
    pub drive: RefCell<Option<Arc<Drive>>>,
    pub syncer: RefCell<Option<Syncer>>,
    pub status: RefCell<Option<Status>>,
    pub tray: RefCell<Option<Rc<tray::Tray>>>,
    /// The file browser, while it's on screen, to hear about sync status.
    pub files: RefCell<Option<Rc<files::Files>>>,
    /// Kept while Drive runs with no window (the tray and the sync folder).
    hold: RefCell<Option<gio::ApplicationHoldGuard>>,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

pub fn ui() -> Option<Rc<Ui>> {
    UI.with(|u| u.borrow().clone())
}

impl Ui {
    pub fn toast(&self, text: &str) {
        let t = adw::Toast::new(text);
        t.set_timeout(4);
        self.toasts.add_toast(t);
    }

    pub fn present(&self) {
        self.window.set_visible(true);
        self.window.present();
    }

    pub fn set_page(&self, page: &impl IsA<gtk::Widget>) {
        self.toasts.set_child(Some(page));
    }

    /// Opens the drive from what's stored (or shows sign-in), off the main thread.
    pub fn route(self: &Rc<Self>) {
        if !store::signed_in() {
            self.signed_out();
            return;
        }
        let spinner = adw::StatusPage::builder().title("Opening your drive…").child(&gtk::Spinner::builder().spinning(true).build()).build();
        self.set_page(&spinner);
        let cloud = self.cloud.clone();
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let opened = gio::spawn_blocking(move || Drive::resume(&cloud)).await;
            match opened {
                Ok(Ok(drive)) => ui.opened(drive),
                Ok(Err(OpenError::SignedOut)) => {
                    store::erase_all();
                    ui.signed_out();
                    ui.toast("You were signed out. Sign in again.");
                }
                Ok(Err(OpenError::Problem(why))) => ui.open_failed(&why),
                Err(_) => ui.open_failed("Drive stopped unexpectedly."),
            }
        });
    }

    fn open_failed(self: &Rc<Self>, why: &str) {
        let retry = gtk::Button::builder().label("Try Again").halign(gtk::Align::Center).css_classes(["pill", "suggested-action"]).build();
        let ui = self.clone();
        retry.connect_clicked(move |_| ui.route());
        let page = adw::StatusPage::builder().icon_name("network-offline-symbolic").title("Couldn't open your drive").description(why).child(&retry).build();
        self.set_page(&page);
    }

    pub fn signed_out(self: &Rc<Self>) {
        *self.syncer.borrow_mut() = None;
        *self.drive.borrow_mut() = None;
        *self.status.borrow_mut() = None;
        *self.files.borrow_mut() = None;
        signin::show(self);
        self.tray_changed();
    }

    /// The drive is open: the browser, and the sync folder if it's on.
    pub fn opened(self: &Rc<Self>, drive: Drive) {
        let drive = Arc::new(drive);
        *self.drive.borrow_mut() = Some(drive.clone());
        files::show(self, &drive);
        self.apply_sync();
        self.tray_changed();
        let mut p = store::prefs();
        if !p.offered {
            p.offered = true;
            store::save_prefs(&p);
            prefs::offer_sync(self);
        }
    }

    /// Starts, restarts or stops the sync thread as Preferences say.
    pub fn apply_sync(self: &Rc<Self>) {
        let p = store::prefs();
        let Some(drive) = self.drive.borrow().clone() else { return };
        let running = self.syncer.borrow().as_ref().map(|s| s.folder.clone());
        if !p.sync {
            *self.syncer.borrow_mut() = None;
            *self.status.borrow_mut() = None;
            self.status_changed();
            return;
        }
        if running.as_ref() == Some(&p.folder) {
            return;
        }
        *self.syncer.borrow_mut() = None;
        *self.status.borrow_mut() = Some(Status::Starting);
        self.status_changed();
        let ui = self.clone();
        let root = drive.root.id.clone();
        let folder = p.folder.clone();
        glib::spawn_future_local(async move {
            let made = { let d = drive.clone(); gio::spawn_blocking(move || d.for_sync()).await };
            let core = match made {
                Ok(Ok(core)) => core,
                Ok(Err(why)) => {
                    *ui.status.borrow_mut() = Some(Status::Failed(why));
                    ui.status_changed();
                    return;
                }
                Err(_) => return,
            };
            let (syncer, updates) = syncer::start(core, root, folder);
            *ui.syncer.borrow_mut() = Some(syncer);
            while let Ok(status) = updates.recv().await {
                let signed_out = status == Status::SignedOut;
                if matches!(status, Status::UpToDate { .. }) {
                    if let Some(f) = ui.files.borrow().clone() {
                        f.reload();
                    }
                }
                *ui.status.borrow_mut() = Some(status);
                ui.status_changed();
                if signed_out {
                    store::erase_all();
                    ui.signed_out();
                    break;
                }
            }
        });
    }

    pub fn sync_now(&self) {
        if let Some(s) = self.syncer.borrow().as_ref() {
            s.now();
        }
    }

    fn status_changed(&self) {
        if let Some(f) = self.files.borrow().clone() {
            f.show_status(self.status.borrow().as_ref());
        }
        self.tray_changed();
    }

    pub fn tray_changed(&self) {
        if let Some(t) = self.tray.borrow().clone() {
            t.update();
        }
    }

    pub fn open_sync_folder(&self) {
        let folder = store::prefs().folder;
        let _ = std::fs::create_dir_all(&folder);
        let _ = gio::AppInfo::launch_default_for_uri(&gio::File::for_path(&folder).uri(), None::<&gio::AppLaunchContext>);
    }

    pub fn sign_out(self: &Rc<Self>) {
        *self.syncer.borrow_mut() = None;
        let cloud = self.cloud.clone();
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let _ = gio::spawn_blocking(move || Drive::sign_out(&cloud)).await;
            let mut p = store::prefs();
            p.sync = false;
            p.offered = false;
            store::save_prefs(&p);
            ui.signed_out();
        });
    }

    /// Runs without a window: the tray and the sync folder keep going.
    fn keep_running(&self, on: bool) {
        if on {
            if self.hold.borrow().is_none() {
                *self.hold.borrow_mut() = Some(self.app.hold());
            }
        } else {
            *self.hold.borrow_mut() = None;
        }
    }
}

fn build(app: &adw::Application, background: bool) {
    if let Some(ui) = ui() {
        if !background {
            ui.present();
        }
        return;
    }
    if let Some(display) = gdk::Display::default() {
        gtk::IconTheme::for_display(&display).add_resource_path("/me/vaultspec/Drive/icons");
    }
    let toasts = adw::ToastOverlay::new();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("VaultSpec Drive")
        .icon_name(APP_ID)
        .default_width(1000)
        .default_height(660)
        .width_request(360)
        .height_request(400)
        .content(&toasts)
        .build();
    let ui = Rc::new(Ui {
        app: app.clone(),
        window: window.clone(),
        toasts,
        cloud: Cloud::default(),
        drive: RefCell::default(),
        syncer: RefCell::default(),
        status: RefCell::default(),
        tray: RefCell::default(),
        files: RefCell::default(),
        hold: RefCell::default(),
    });
    UI.with(|u| *u.borrow_mut() = Some(ui.clone()));
    let _ = std::fs::remove_dir_all(store::open_folder());
    // Closing the window leaves Drive in the tray while it syncs; otherwise it quits
    window.connect_close_request(|w| {
        if let Some(ui) = crate::ui() {
            let stay = ui.tray.borrow().as_ref().is_some_and(|t| t.shown()) && ui.syncer.borrow().is_some();
            ui.keep_running(stay);
            if stay {
                w.set_visible(false);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    actions(app);
    tray::apply(&ui);
    ui.route();
    if background && store::prefs().sync && store::signed_in() {
        ui.keep_running(true);
    } else {
        ui.present();
    }
}

fn actions(app: &adw::Application) {
    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &adw::Application, _, _| {
            if let Some(ui) = ui() {
                ui.keep_running(false);
                *ui.syncer.borrow_mut() = None;
            }
            app.quit();
        })
        .build();
    let prefs = gio::ActionEntry::builder("preferences").activate(|_: &adw::Application, _, _| if let Some(ui) = ui() { prefs::show(&ui) }).build();
    let about = gio::ActionEntry::builder("about").activate(|_: &adw::Application, _, _| if let Some(ui) = ui() { about(&ui) }).build();
    app.add_action_entries([quit, prefs, about]);
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.set_accels_for_action("app.preferences", &["<Control>comma"]);
}

fn about(ui: &Ui) {
    let about = adw::AboutDialog::builder()
        .application_name("VaultSpec Drive")
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .developer_name("VaultSpec")
        .website("https://vaultspec.in")
        .license_type(gtk::License::Gpl30Only)
        .comments("End-to-end encrypted files. Everything is encrypted on this computer before it's stored.")
        .build();
    about.present(Some(&ui.window));
}

fn main() -> glib::ExitCode {
    gio::resources_register_include!("drive.gresource").expect("resources");
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE).build();
    app.connect_command_line(|app, cmd| {
        let background = cmd.arguments().iter().any(|a| a.to_str() == Some("--background"));
        build(app, background);
        glib::ExitCode::SUCCESS
    });
    app.run()
}
