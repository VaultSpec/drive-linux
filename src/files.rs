//! The open drive: a sidebar (My files, Shared with me, Trash, storage and the sync folder's status) and a folder as a
//! table. Double-click opens, right-click for the rest; files dropped on the window are encrypted and uploaded.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adw::prelude::*;
use drive_ffi::{DriveClient, DriveError, Entry, SharedEntry, Transfer};
use gtk::glib::BoxedAnyObject;
use gtk::{gdk, gio, glib};

use crate::Ui;
use crate::session::{Drive, describe};
use crate::syncer::Status;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Files,
    Shared,
    Trash,
}

/// A row: one of my files, or something shared with me (with who and the role).
#[derive(Clone)]
struct Row {
    entry: Entry,
    shared: Option<SharedEntry>,
}

/// A folder opened in the trail: whose it is and whether I may change it.
#[derive(Clone)]
struct Opened {
    folder: Entry,
    can_edit: bool,
    own: bool,
}

/// Uploads and downloads in progress, for the bar at the bottom.
#[derive(Default)]
struct Moving {
    items: Vec<(String, Arc<Mutex<(i64, i64)>>)>,
}

struct Progress {
    shown: Arc<Mutex<(i64, i64)>>,
    stop: Arc<AtomicBool>,
}

impl Transfer for Progress {
    fn progress(&self, done: i64, total: i64) -> bool {
        if let Ok(mut s) = self.shown.lock() {
            *s = (done, total.max(s.1));
        }
        !self.stop.load(Ordering::Relaxed)
    }
}

pub struct Files {
    ui: Weak<Ui>,
    drive: Arc<Drive>,
    place: Cell<Place>,
    trail: RefCell<Vec<Opened>>,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    view: gtk::ColumnView,
    content: gtk::Stack,
    empty: adw::StatusPage,
    title: adw::WindowTitle,
    back: gtk::Button,
    new_folder: gtk::Button,
    upload: gtk::Button,
    empty_trash: gtk::Button,
    storage: gtk::LevelBar,
    storage_label: gtk::Label,
    sync_icon: gtk::Image,
    sync_label: gtk::Label,
    sync_open: gtk::Button,
    moving: RefCell<Moving>,
    stop: RefCell<Arc<AtomicBool>>,
    bar: gtk::Revealer,
    bar_label: gtk::Label,
    bar_progress: gtk::ProgressBar,
    /// Each load gets a number; an older answer arriving late is dropped.
    load_id: Cell<u64>,
}

fn client(f: &Files) -> Arc<DriveClient> {
    f.drive.client.clone()
}

fn bytes(n: i64) -> String {
    glib::format_size(n.max(0) as u64).to_string()
}

fn when(ms: Option<i64>) -> String {
    let Some(ms) = ms else { return "—".into() };
    glib::DateTime::from_unix_local(ms / 1000).ok().and_then(|d| d.format("%e %b %Y, %H:%M").ok()).map(|s| s.trim().to_string()).unwrap_or_else(|| "—".into())
}

fn icon(entry: &Entry) -> gio::Icon {
    if entry.folder {
        return gio::ThemedIcon::new("folder").upcast();
    }
    let guessed = entry
        .media_type
        .as_deref()
        .and_then(gio::content_type_from_mime_type)
        .map(|t| t.to_string())
        .unwrap_or_else(|| gio::content_type_guess(Some(&entry.name), None).0.to_string());
    gio::content_type_get_icon(&guessed)
}

fn media_type(name: &str) -> String {
    let (t, _) = gio::content_type_guess(Some(name), None);
    gio::content_type_get_mime_type(&t).map(|m| m.to_string()).unwrap_or_else(|| "application/octet-stream".into())
}

fn row_of(obj: &glib::Object) -> Option<Row> {
    obj.downcast_ref::<BoxedAnyObject>().map(|b| b.borrow::<Row>().clone())
}

/// A file name that's safe on disk.
fn safe(name: &str) -> String {
    let n = name.replace(['/', '\0'], "-");
    if n.is_empty() || n.starts_with('.') { format!("file{n}") } else { n }
}

pub fn show(ui: &Rc<Ui>, drive: &Arc<Drive>) {
    let f = Files::new(ui, drive);
    *ui.files.borrow_mut() = Some(f.clone());
    f.show_status(ui.status.borrow().as_ref());
    f.go(Place::Files);
    f.refresh_storage();
}

impl Files {
    fn new(ui: &Rc<Ui>, drive: &Arc<Drive>) -> Rc<Self> {
        let store = gio::ListStore::new::<BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let view = gtk::ColumnView::builder().model(&selection).reorderable(false).show_row_separators(false).css_classes(["data-table"]).build();
        let f = Rc::new(Files {
            ui: Rc::downgrade(ui),
            drive: drive.clone(),
            place: Cell::new(Place::Files),
            trail: RefCell::default(),
            store,
            selection,
            view,
            content: gtk::Stack::new(),
            empty: adw::StatusPage::new(),
            title: adw::WindowTitle::new("My files", ""),
            back: gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text("Back").visible(false).build(),
            new_folder: gtk::Button::builder().icon_name("folder-new-symbolic").tooltip_text("New Folder (Ctrl+Shift+N)").build(),
            upload: gtk::Button::builder().icon_name("document-send-symbolic").tooltip_text("Upload Files (Ctrl+U)").build(),
            empty_trash: gtk::Button::builder().label("Empty Trash").css_classes(["destructive-action"]).visible(false).build(),
            storage: gtk::LevelBar::builder().min_value(0.0).max_value(1.0).build(),
            storage_label: gtk::Label::builder().css_classes(["caption", "dim-label"]).xalign(0.0).build(),
            sync_icon: gtk::Image::from_icon_name("emblem-synchronizing-symbolic"),
            sync_label: gtk::Label::builder().css_classes(["caption"]).xalign(0.0).wrap(true).hexpand(true).build(),
            sync_open: gtk::Button::builder().icon_name("folder-open-symbolic").tooltip_text("Open the sync folder").css_classes(["flat", "circular"]).valign(gtk::Align::Center).build(),
            moving: RefCell::default(),
            stop: RefCell::new(Arc::new(AtomicBool::new(false))),
            bar: gtk::Revealer::builder().transition_type(gtk::RevealerTransitionType::SlideUp).build(),
            bar_label: gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::Middle).build(),
            bar_progress: gtk::ProgressBar::builder().valign(gtk::Align::Center).width_request(160).build(),
            load_id: Cell::new(0),
        });
        f.columns();
        f.layout(ui);
        f.wire(ui);
        f
    }

    // ── Layout

    fn columns(self: &Rc<Self>) {
        let name = gtk::SignalListItemFactory::new();
        let weak = Rc::downgrade(self);
        name.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("item");
            let b = gtk::Box::builder().spacing(10).build();
            if let Some(f) = weak.upgrade() {
                f.cell_menu(b.upcast_ref(), &item.downgrade());
            }
            b.append(&gtk::Image::builder().pixel_size(24).build());
            b.append(&gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build());
            item.set_child(Some(&b));
        });
        name.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("item");
            let (Some(row), Some(b)) = (item.item().and_then(|o| row_of(&o)), item.child().and_downcast::<gtk::Box>()) else { return };
            if let Some(img) = b.first_child().and_downcast::<gtk::Image>() {
                img.set_from_gicon(&icon(&row.entry));
            }
            if let Some(l) = b.last_child().and_downcast::<gtk::Label>() {
                l.set_label(&row.entry.name);
            }
        });
        let text = |get: fn(&Row) -> String, numeric: bool| {
            let fac = gtk::SignalListItemFactory::new();
            let weak = Rc::downgrade(self);
            fac.connect_setup(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("item");
                let mut classes = vec!["dim-label"];
                if numeric {
                    classes.push("numeric");
                }
                let label = gtk::Label::builder().xalign(0.0).css_classes(classes).ellipsize(gtk::pango::EllipsizeMode::End).build();
                if let Some(f) = weak.upgrade() {
                    f.cell_menu(label.upcast_ref(), &item.downgrade());
                }
                item.set_child(Some(&label));
            });
            fac.connect_bind(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("item");
                if let (Some(row), Some(l)) = (item.item().and_then(|o| row_of(&o)), item.child().and_downcast::<gtk::Label>()) {
                    l.set_label(&get(&row));
                }
            });
            fac
        };
        let col = |title: &str, fac: gtk::SignalListItemFactory, expand: bool, width: i32| {
            let c = gtk::ColumnViewColumn::builder().title(title).factory(&fac).expand(expand).resizable(true).build();
            if width > 0 {
                c.set_fixed_width(width);
            }
            c
        };
        self.view.append_column(&col("Name", name, true, 0));
        self.view.append_column(&col(
            "Modified",
            text(|r| if let Some(s) = &r.shared { s.from.clone() } else { when(r.entry.modified_ms.or(r.entry.updated_ms)) }, false),
            false,
            190,
        ));
        self.view.append_column(&col(
            "Size",
            text(
                |r| match &r.shared {
                    Some(s) => if s.role == "edit" { "Can edit".into() } else { "Can view".into() },
                    None if r.entry.folder => "—".into(),
                    None => bytes(r.entry.size),
                },
                true,
            ),
            false,
            110,
        ));
    }

    fn layout(self: &Rc<Self>, ui: &Rc<Ui>) {
        // Sidebar
        let places = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        for (icon, label) in [("folder-symbolic", "My files"), ("system-users-symbolic", "Shared with me"), ("user-trash-symbolic", "Trash")] {
            let b = gtk::Box::builder().spacing(12).margin_top(6).margin_bottom(6).margin_start(6).build();
            b.append(&gtk::Image::from_icon_name(icon));
            b.append(&gtk::Label::new(Some(label)));
            places.append(&b);
        }
        places.select_row(places.row_at_index(0).as_ref());
        let weak = Rc::downgrade(self);
        places.connect_row_activated(move |_, row| {
            if let Some(f) = weak.upgrade() {
                f.go([Place::Files, Place::Shared, Place::Trash][row.index().clamp(0, 2) as usize]);
                if let Some(split) = f.view.ancestor(adw::NavigationSplitView::static_type()).and_downcast::<adw::NavigationSplitView>() {
                    split.set_show_content(true);
                }
            }
        });
        let sync_row = gtk::Box::builder().spacing(8).build();
        sync_row.append(&self.sync_icon);
        sync_row.append(&self.sync_label);
        sync_row.append(&self.sync_open);
        let footer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).margin_start(12).margin_end(12).margin_bottom(12).build();
        footer.append(&sync_row);
        footer.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        footer.append(&self.storage);
        footer.append(&self.storage_label);
        let side_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        side_box.append(&gtk::ScrolledWindow::builder().child(&places).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build());
        side_box.append(&footer);
        let side_header = adw::HeaderBar::new();
        side_header.set_title_widget(Some(&adw::WindowTitle::new("VaultSpec Drive", &self.drive.account.name())));
        let menu = gio::Menu::new();
        let sync = gio::Menu::new();
        sync.append(Some("Sync Now"), Some("files.sync-now"));
        sync.append(Some("Open Sync Folder"), Some("files.open-sync"));
        menu.append_section(None, &sync);
        let app = gio::Menu::new();
        app.append(Some("Preferences"), Some("app.preferences"));
        app.append(Some("About VaultSpec Drive"), Some("app.about"));
        app.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &app);
        side_header.pack_end(&gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).primary(true).tooltip_text("Menu").build());
        let side = adw::ToolbarView::new();
        side.add_top_bar(&side_header);
        side.set_content(Some(&side_box));

        // Content
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&self.title));
        header.pack_start(&self.back);
        header.pack_end(&self.upload);
        header.pack_end(&self.new_folder);
        header.pack_end(&self.empty_trash);
        let scroll = gtk::ScrolledWindow::builder().child(&self.view).vexpand(true).build();
        self.content.add_named(&scroll, Some("list"));
        self.content.add_named(&self.empty, Some("empty"));
        self.content.add_named(&gtk::Spinner::builder().spinning(true).halign(gtk::Align::Center).valign(gtk::Align::Center).width_request(32).build(), Some("loading"));
        let stop = gtk::Button::builder().icon_name("process-stop-symbolic").tooltip_text("Stop").css_classes(["flat", "circular"]).build();
        let weak = Rc::downgrade(self);
        stop.connect_clicked(move |_| {
            if let Some(f) = weak.upgrade() {
                f.stop.borrow().store(true, Ordering::Relaxed);
            }
        });
        let bar_box = gtk::Box::builder().spacing(12).margin_start(12).margin_end(6).margin_top(6).margin_bottom(6).build();
        bar_box.append(&self.bar_label);
        bar_box.append(&self.bar_progress);
        bar_box.append(&stop);
        self.bar.set_child(Some(&bar_box));
        let main = adw::ToolbarView::new();
        main.add_top_bar(&header);
        main.set_content(Some(&self.content));
        main.add_bottom_bar(&self.bar);

        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::builder().title("VaultSpec Drive").child(&side).build())
            .content(&adw::NavigationPage::builder().title("Files").child(&main).build())
            .min_sidebar_width(200.0)
            .max_sidebar_width(260.0)
            .show_content(true)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, 600.0, adw::LengthUnit::Sp));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        ui.window.add_breakpoint(narrow);
        ui.set_page(&split);
    }

    // ── Behaviour

    fn wire(self: &Rc<Self>, ui: &Rc<Ui>) {
        let weak = Rc::downgrade(self);
        self.back.connect_clicked(move |_| if let Some(f) = weak.upgrade() { f.up() });
        let weak = Rc::downgrade(self);
        self.new_folder.connect_clicked(move |_| if let Some(f) = weak.upgrade() { f.ask_name(None) });
        let weak = Rc::downgrade(self);
        self.upload.connect_clicked(move |_| if let Some(f) = weak.upgrade() { f.pick_uploads() });
        let weak = Rc::downgrade(self);
        self.empty_trash.connect_clicked(move |_| if let Some(f) = weak.upgrade() { f.confirm_empty() });
        let u = Rc::downgrade(ui);
        self.sync_open.connect_clicked(move |_| if let Some(ui) = u.upgrade() { ui.open_sync_folder() });
        let weak = Rc::downgrade(self);
        self.view.connect_activate(move |_, pos| {
            if let Some(f) = weak.upgrade() {
                if let Some(row) = f.store.item(pos).and_then(|o| row_of(&o)) {
                    f.open(row);
                }
            }
        });

        // Right-click on the empty part of the table: the folder's own menu
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |g, _, x, y| {
            // Rows claim their own clicks; this is the space below them
            let Some(f) = weak.upgrade() else { return };
            f.selection.unselect_all();
            f.context_menu(g.widget().as_ref(), x, y);
        });
        self.view.add_controller(click);

        // Files dropped from the file manager are uploaded here
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let (Some(f), Ok(list)) = (weak.upgrade(), value.get::<gdk::FileList>()) else { return false };
            let paths: Vec<PathBuf> = list.files().iter().filter_map(|f| f.path()).collect();
            match f.here() {
                Some(o) if o.can_edit && f.place.get() != Place::Trash => {
                    f.upload_paths(paths, o.folder.id.clone());
                    true
                }
                _ => false,
            }
        });
        self.content.add_controller(drop);

        // Actions on what's selected, for the menu and keys
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, run: fn(&Rc<Files>)| {
            let a = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            a.connect_activate(move |_, _| if let Some(f) = weak.upgrade() { run(&f) });
            group.add_action(&a);
        };
        add("open", |f| if let Some(r) = f.selected().first().cloned() { f.open(r) });
        add("download", |f| if let Some(r) = f.selected().first().cloned() { f.save_as(r.entry) });
        add("rename", |f| if let Some(r) = f.selected().first().cloned() { f.ask_name(Some(r.entry)) });
        add("link", |f| if let Some(r) = f.selected().first().cloned() { f.share_link(r.entry) });
        add("trash", |f| f.trash_selected());
        add("restore", |f| f.restore_selected());
        add("erase", |f| f.confirm_erase());
        add("leave", |f| if let Some(r) = f.selected().first().cloned() { f.leave(r) });
        add("new-folder", |f| if f.editable() { f.ask_name(None) });
        add("upload", |f| if f.editable() { f.pick_uploads() });
        add("reload", |f| f.reload());
        add("sync-now", |f| if let Some(ui) = f.ui.upgrade() { ui.sync_now() });
        add("open-sync", |f| if let Some(ui) = f.ui.upgrade() { ui.open_sync_folder() });
        ui.window.insert_action_group("files", Some(&group));
        let keys = gtk::ShortcutController::new();
        keys.set_scope(gtk::ShortcutScope::Global);
        for (trigger, action) in [
            ("Delete", "files.trash"),
            ("F2", "files.rename"),
            ("<Control><Shift>n", "files.new-folder"),
            ("<Control>u", "files.upload"),
            ("<Control>r", "files.reload"),
            ("F5", "files.reload"),
            ("<Alt>Left", "files.back"),
        ] {
            if let Some(t) = gtk::ShortcutTrigger::parse_string(trigger) {
                keys.add_shortcut(gtk::Shortcut::new(Some(t), Some(gtk::NamedAction::new(action))));
            }
        }
        let back = gio::SimpleAction::new("back", None);
        let weak = Rc::downgrade(self);
        back.connect_activate(move |_, _| if let Some(f) = weak.upgrade() { f.up() });
        group.add_action(&back);
        self.view.add_controller(keys);
    }

    /// Right-click on a row's cell: select that row (keeping a selection it's part of), then the menu.
    fn cell_menu(self: &Rc<Self>, cell: &gtk::Widget, item: &glib::WeakRef<gtk::ListItem>) {
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let (weak, item) = (Rc::downgrade(self), item.clone());
        click.connect_pressed(move |g, _, x, y| {
            let (Some(f), Some(item)) = (weak.upgrade(), item.upgrade()) else { return };
            g.set_state(gtk::EventSequenceState::Claimed);
            let pos = item.position();
            if pos != gtk::INVALID_LIST_POSITION && !f.selection.is_selected(pos) {
                f.selection.select_item(pos, true);
            }
            let widget = g.widget();
            f.context_menu(widget.as_ref(), x, y);
        });
        cell.add_controller(click);
    }

    fn context_menu(self: &Rc<Self>, at: Option<&gtk::Widget>, x: f64, y: f64) {
        let chosen = self.selected();
        let menu = gio::Menu::new();
        let here = self.here();
        let edit = here.as_ref().is_some_and(|o| o.can_edit);
        match self.place.get() {
            Place::Trash => {
                if !chosen.is_empty() {
                    menu.append(Some("Put Back"), Some("files.restore"));
                    menu.append(Some("Delete Forever…"), Some("files.erase"));
                }
            }
            place => {
                if chosen.is_empty() {
                    if edit {
                        menu.append(Some("New Folder…"), Some("files.new-folder"));
                        menu.append(Some("Upload Files…"), Some("files.upload"));
                    }
                } else {
                    let one = chosen.len() == 1;
                    let first = &chosen[0];
                    if one {
                        menu.append(Some("Open"), Some("files.open"));
                        if !first.entry.folder {
                            menu.append(Some("Download…"), Some("files.download"));
                        }
                    }
                    let more = gio::Menu::new();
                    if place == Place::Shared && first.shared.is_some() {
                        if one {
                            more.append(Some("Leave…"), Some("files.leave"));
                        }
                    } else {
                        let own = here.as_ref().is_some_and(|o| o.own);
                        if one && own {
                            more.append(Some("Copy Link…"), Some("files.link"));
                        }
                        if one && edit {
                            more.append(Some("Rename…"), Some("files.rename"));
                        }
                        if edit {
                            more.append(Some(if one { "Move to Trash" } else { "Move Items to Trash" }), Some("files.trash"));
                        }
                    }
                    menu.append_section(None, &more);
                }
            }
        }
        if menu.n_items() == 0 {
            return;
        }
        let pop = gtk::PopoverMenu::from_model(Some(&menu));
        pop.set_has_arrow(false);
        pop.set_parent(at.unwrap_or(self.view.upcast_ref()));
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        pop.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        pop.popup();
    }

    fn selected(&self) -> Vec<Row> {
        let set = self.selection.selection();
        let mut out = vec![];
        for i in 0..self.store.n_items() {
            if set.contains(i) {
                if let Some(r) = self.store.item(i).and_then(|o| row_of(&o)) {
                    out.push(r);
                }
            }
        }
        out
    }

    fn here(&self) -> Option<Opened> {
        self.trail.borrow().last().cloned()
    }

    fn editable(&self) -> bool {
        self.place.get() != Place::Trash && self.here().is_some_and(|o| o.can_edit)
    }

    fn go(self: &Rc<Self>, place: Place) {
        self.place.set(place);
        let mut trail = self.trail.borrow_mut();
        trail.clear();
        if place == Place::Files {
            trail.push(Opened { folder: self.drive.root.clone(), can_edit: true, own: true });
        }
        drop(trail);
        self.reload();
    }

    fn up(self: &Rc<Self>) {
        let mut trail = self.trail.borrow_mut();
        let min = if self.place.get() == Place::Files { 1 } else { 0 };
        if trail.len() > min {
            trail.pop();
        }
        drop(trail);
        self.reload();
    }

    fn open(self: &Rc<Self>, row: Row) {
        if self.place.get() == Place::Trash {
            return;
        }
        if row.entry.folder {
            let (can_edit, own) = match &row.shared {
                Some(s) => (s.role == "edit", false),
                None => self.here().map(|o| (o.can_edit, o.own)).unwrap_or((true, true)),
            };
            self.trail.borrow_mut().push(Opened { folder: row.entry, can_edit, own });
            self.reload();
        } else {
            self.open_file(row.entry);
        }
    }

    /// Shows the folder in front (or the place's list).
    pub fn reload(self: &Rc<Self>) {
        let place = self.place.get();
        let here = self.here();
        let trail = self.trail.borrow().clone();
        let title = match (&here, place) {
            (Some(o), Place::Files) if trail.len() == 1 => "My files".to_string(),
            (Some(o), _) => o.folder.name.clone(),
            (None, Place::Shared) => "Shared with me".into(),
            (None, _) => "Trash".into(),
        };
        let path: Vec<String> = match place {
            Place::Files => std::iter::once("My files".to_string()).chain(trail.iter().skip(1).map(|o| o.folder.name.clone())).collect(),
            Place::Shared => std::iter::once("Shared with me".to_string()).chain(trail.iter().map(|o| o.folder.name.clone())).collect(),
            Place::Trash => vec![],
        };
        self.title.set_title(&title);
        self.title.set_subtitle(&if path.len() > 1 { path[..path.len() - 1].join(" / ") } else { String::new() });
        let min = if place == Place::Files { 1 } else { 0 };
        self.back.set_visible(trail.len() > min);
        let edit = self.editable();
        self.new_folder.set_visible(edit);
        self.upload.set_visible(edit);
        self.empty_trash.set_visible(place == Place::Trash);
        if self.store.n_items() == 0 {
            self.content.set_visible_child_name("loading");
        }
        let id = self.load_id.get() + 1;
        self.load_id.set(id);
        let c = client(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || -> Result<Vec<Row>, DriveError> {
                let plain = |v: Vec<Entry>| v.into_iter().map(|entry| Row { entry, shared: None }).collect::<Vec<_>>();
                Ok(match (place, here) {
                    (Place::Trash, _) => plain(c.trash_list()?),
                    (Place::Shared, None) => c.shared_with_me()?.into_iter().map(|s| Row { entry: s.entry.clone(), shared: Some(s) }).collect(),
                    (_, Some(o)) => plain(c.children(o.folder.id)?.into_iter().filter(|e| !e.in_trash).collect()),
                    (_, None) => vec![],
                })
            })
            .await;
            let Some(f) = weak.upgrade() else { return };
            if f.load_id.get() != id {
                return;
            }
            match result {
                Ok(Ok(mut rows)) => {
                    rows.sort_by(|a, b| b.entry.folder.cmp(&a.entry.folder).then_with(|| a.entry.name.to_lowercase().cmp(&b.entry.name.to_lowercase())));
                    let objects: Vec<BoxedAnyObject> = rows.into_iter().map(BoxedAnyObject::new).collect();
                    f.store.splice(0, f.store.n_items(), &objects);
                    if objects.is_empty() {
                        f.show_empty(place, edit);
                    } else {
                        f.content.set_visible_child_name("list");
                    }
                }
                Ok(Err(e)) => {
                    if f.store.n_items() == 0 {
                        f.empty.set_icon_name(Some("dialog-warning-symbolic"));
                        f.empty.set_title("Couldn't open this folder");
                        f.empty.set_description(Some(&describe(&e)));
                        f.content.set_visible_child_name("empty");
                    } else if let Some(ui) = f.ui.upgrade() {
                        ui.toast(&describe(&e));
                    }
                    if matches!(e, DriveError::SignedOut) {
                        if let Some(ui) = f.ui.upgrade() {
                            crate::store::erase_all();
                            ui.signed_out();
                        }
                    }
                }
                Err(_) => {}
            }
        });
    }

    fn show_empty(&self, place: Place, edit: bool) {
        let (icon, title, text) = match place {
            Place::Trash => ("user-trash-symbolic", "Trash is empty", "Things you move to Trash wait here until you delete them."),
            Place::Shared if self.here().is_none() => ("system-users-symbolic", "Nothing shared with you", "When someone shares a file or folder with your VaultSpec address, it shows here."),
            _ if edit => ("folder-symbolic", "Nothing here yet", "Drop files here, or choose Upload. They're encrypted on this computer first."),
            _ => ("folder-symbolic", "This folder is empty", ""),
        };
        self.empty.set_icon_name(Some(icon));
        self.empty.set_title(title);
        self.empty.set_description(Some(text));
        self.content.set_visible_child_name("empty");
    }

    pub fn refresh_storage(self: &Rc<Self>) {
        let c = client(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(Ok(s)) = gio::spawn_blocking(move || c.storage()).await {
                if let Some(f) = weak.upgrade() {
                    f.storage.set_value(if s.limit > 0 { (s.used as f64 / s.limit as f64).min(1.0) } else { 0.0 });
                    f.storage_label.set_label(&format!("{} of {} used", bytes(s.used), bytes(s.limit)));
                }
            }
        });
    }

    pub fn show_status(&self, status: Option<&Status>) {
        let (icon, text) = match status {
            None => ("folder-symbolic", "Sync folder off".to_string()),
            Some(s @ Status::UpToDate { problems, .. }) if problems.is_empty() => ("emblem-ok-symbolic", s.text()),
            Some(s @ (Status::Starting | Status::Syncing { .. })) => ("emblem-synchronizing-symbolic", s.text()),
            Some(s @ Status::Offline) => ("network-offline-symbolic", s.text()),
            Some(s) => ("dialog-warning-symbolic", s.text()),
        };
        self.sync_icon.set_icon_name(Some(icon));
        self.sync_label.set_label(&text);
        self.sync_open.set_visible(status.is_some());
        if let Some(Status::UpToDate { problems, .. }) = status {
            let tip = problems.join("\n");
            self.sync_label.set_tooltip_text((!tip.is_empty()).then_some(tip.as_str()));
        } else {
            self.sync_label.set_tooltip_text(None);
        }
    }

    // ── Transfers

    fn track(self: &Rc<Self>, name: &str) -> Progress {
        let shown = Arc::new(Mutex::new((0i64, 0i64)));
        self.moving.borrow_mut().items.push((name.to_string(), shown.clone()));
        if !self.bar.reveals_child() {
            self.stop.replace(Arc::new(AtomicBool::new(false)));
            self.bar.set_reveal_child(true);
            let weak = Rc::downgrade(self);
            glib::timeout_add_local(Duration::from_millis(250), move || {
                let Some(f) = weak.upgrade() else { return glib::ControlFlow::Break };
                let m = f.moving.borrow();
                if m.items.is_empty() {
                    f.bar.set_reveal_child(false);
                    return glib::ControlFlow::Break;
                }
                let (done, total) = m.items.iter().fold((0i64, 0i64), |(d, t), (_, s)| {
                    let s = s.lock().map(|s| *s).unwrap_or((0, 0));
                    (d + s.0, t + s.1)
                });
                let label = if m.items.len() == 1 { m.items[0].0.clone() } else { format!("{} files", m.items.len()) };
                f.bar_label.set_label(&format!("{label} · {} of {}", bytes(done), bytes(total)));
                f.bar_progress.set_fraction(if total > 0 { done as f64 / total as f64 } else { 0.0 });
                glib::ControlFlow::Continue
            });
        }
        Progress { shown, stop: self.stop.borrow().clone() }
    }

    fn untrack(&self, name: &str) {
        let mut m = self.moving.borrow_mut();
        if let Some(i) = m.items.iter().position(|(n, _)| n == name) {
            m.items.remove(i);
        }
    }

    fn pick_uploads(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(folder) = self.here().map(|o| o.folder.id) else { return };
        let dialog = gtk::FileDialog::builder().title("Upload Files").modal(true).build();
        let weak = Rc::downgrade(self);
        dialog.open_multiple(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
            let (Some(f), Ok(list)) = (weak.upgrade(), result) else { return };
            let paths: Vec<PathBuf> = (0..list.n_items()).filter_map(|i| list.item(i).and_downcast::<gio::File>()?.path()).collect();
            f.upload_paths(paths, folder.clone());
        });
    }

    /// Uploads files and folders (folders are made in the drive and filled), one after another.
    fn upload_paths(self: &Rc<Self>, paths: Vec<PathBuf>, folder: String) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut queue: Vec<(PathBuf, String)> = paths.into_iter().map(|p| (p, folder.clone())).collect();
            let mut failed = vec![];
            while let Some((path, parent)) = queue.pop() {
                let Some(f) = weak.upgrade() else { return };
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                if name.is_empty() || drive_core::sync::ignored(&name) {
                    continue;
                }
                let c = client(&f);
                if path.is_dir() {
                    let n = name.clone();
                    match gio::spawn_blocking(move || c.folder_named(parent, n)).await {
                        Ok(Ok(made)) => {
                            if let Ok(read) = std::fs::read_dir(&path) {
                                queue.extend(read.flatten().map(|e| (e.path(), made.id.clone())));
                            }
                        }
                        Ok(Err(e)) => failed.push(format!("{name}: {}", describe(&e))),
                        Err(_) => {}
                    }
                    continue;
                }
                let progress = f.track(&name);
                let modified = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
                let (p, n, media) = (path.to_string_lossy().to_string(), name.clone(), media_type(&name));
                let stopped = progress.stop.clone();
                let result = gio::spawn_blocking(move || c.upload(p, n, media, modified, Some(parent), None, None, Arc::new(progress))).await;
                f.untrack(&name);
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(DriveError::Cancelled)) => break,
                    Ok(Err(e)) => failed.push(format!("{name}: {}", describe(&e))),
                    Err(_) => {}
                }
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
            }
            let Some(f) = weak.upgrade() else { return };
            f.reload();
            f.refresh_storage();
            if let Some(ui) = f.ui.upgrade() {
                match failed.len() {
                    0 => {}
                    1 => ui.toast(&failed[0]),
                    n => ui.toast(&format!("{n} files couldn't be uploaded")),
                }
            }
        });
    }

    /// Downloads and decrypts to a path, with progress. Returns whether it worked.
    async fn download_to(self: &Rc<Self>, entry: &Entry, target: PathBuf) -> bool {
        let progress = self.track(&entry.name);
        let (c, id, path) = (client(self), entry.id.clone(), target.to_string_lossy().to_string());
        let result = gio::spawn_blocking(move || c.download(id, path, Arc::new(progress))).await;
        self.untrack(&entry.name);
        match result {
            Ok(Ok(_)) => true,
            Ok(Err(DriveError::Cancelled)) => {
                let _ = std::fs::remove_file(&target);
                false
            }
            Ok(Err(e)) => {
                let _ = std::fs::remove_file(&target);
                if let Some(ui) = self.ui.upgrade() {
                    ui.toast(&format!("{}: {}", entry.name, describe(&e)));
                }
                false
            }
            Err(_) => false,
        }
    }

    /// Opens a file in the app for its kind: a decrypted copy in Drive's cache, cleared when Drive starts.
    fn open_file(self: &Rc<Self>, entry: Entry) {
        let dir = crate::store::open_folder().join(&entry.id);
        let target = dir.join(safe(&entry.name));
        let stamp = dir.join(".revision");
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(f) = weak.upgrade() else { return };
            let fresh = entry.revision_id.as_deref().is_some_and(|r| std::fs::read_to_string(&stamp).ok().as_deref() == Some(r)) && target.exists();
            if !fresh {
                let _ = std::fs::remove_dir_all(&dir);
                if std::fs::create_dir_all(&dir).is_err() {
                    return;
                }
                if !f.download_to(&entry, target.clone()).await {
                    return;
                }
                let _ = std::fs::write(&stamp, entry.revision_id.clone().unwrap_or_default());
            }
            launch(&target);
        });
    }

    fn save_as(self: &Rc<Self>, entry: Entry) {
        if entry.folder {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let downloads = glib::user_special_dir(glib::UserDirectory::Downloads);
        let mut dialog = gtk::FileDialog::builder().title("Download").initial_name(safe(&entry.name)).modal(true);
        if let Some(d) = downloads {
            dialog = dialog.initial_folder(&gio::File::for_path(d));
        }
        let weak = Rc::downgrade(self);
        dialog.build().save(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
            let (Some(f), Ok(file)) = (weak.upgrade(), result) else { return };
            let Some(path) = file.path() else { return };
            glib::spawn_future_local(async move {
                if f.download_to(&entry, path.clone()).await {
                    if let Some(ui) = f.ui.upgrade() {
                        ui.toast(&format!("Saved {}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
                    }
                }
            });
        });
    }

    // ── Changes

    /// Runs a change off the main thread; on success the list reloads, on failure the problem shows.
    fn change(self: &Rc<Self>, work: impl FnOnce(&DriveClient) -> Result<(), DriveError> + Send + 'static, done: &'static str) {
        let c = client(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || work(&c)).await;
            let Some(f) = weak.upgrade() else { return };
            let ui = f.ui.upgrade();
            match result {
                Ok(Ok(())) => {
                    if !done.is_empty() {
                        if let Some(ui) = &ui {
                            ui.toast(done);
                        }
                    }
                    if let Some(ui) = &ui {
                        ui.sync_now();
                    }
                }
                Ok(Err(e)) => {
                    if let Some(ui) = &ui {
                        ui.toast(&describe(&e));
                    }
                }
                Err(_) => {}
            }
            f.reload();
            f.refresh_storage();
        });
    }

    fn ask_name(self: &Rc<Self>, renaming: Option<Entry>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(folder) = self.here().map(|o| o.folder.id) else { return };
        let new = renaming.is_none();
        let dialog = adw::AlertDialog::new(Some(if new { "New Folder" } else { "Rename" }), None);
        let entry = gtk::Entry::builder().activates_default(true).text(renaming.as_ref().map(|e| e.name.as_str()).unwrap_or("")).build();
        dialog.set_extra_child(Some(&entry));
        dialog.add_responses(&[("cancel", "Cancel"), ("ok", if new { "Create" } else { "Rename" })]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let e = entry.clone();
        dialog.connect_response(None, move |_, response| {
            let name = e.text().trim().to_string();
            let Some(f) = weak.upgrade() else { return };
            if response != "ok" || name.is_empty() {
                return;
            }
            match &renaming {
                None => {
                    let parent = folder.clone();
                    f.change(move |c| c.create_folder(parent, name).map(|_| ()), "");
                }
                Some(old) if old.name != name => {
                    let id = old.id.clone();
                    f.change(move |c| c.rename(id, name).map(|_| ()), "");
                }
                _ => {}
            }
        });
        dialog.present(Some(&ui.window));
        entry.grab_focus();
        if let Some(old) = self.selected().first().filter(|_| !new) {
            // Select the name without its extension, as file managers do
            let stem = old.entry.name.rfind('.').filter(|i| *i > 0 && !old.entry.folder).unwrap_or(old.entry.name.chars().count());
            entry.select_region(0, stem as i32);
        }
    }

    fn trash_selected(self: &Rc<Self>) {
        if !self.editable() {
            return;
        }
        let ids: Vec<String> = self.selected().into_iter().filter(|r| r.shared.is_none()).map(|r| r.entry.id).collect();
        if ids.is_empty() {
            return;
        }
        let n = ids.len();
        self.change(move |c| ids.into_iter().try_for_each(|id| c.trash(id)), if n == 1 { "Moved to Trash" } else { "Moved to Trash" });
    }

    fn restore_selected(self: &Rc<Self>) {
        let ids: Vec<String> = self.selected().into_iter().map(|r| r.entry.id).collect();
        self.change(move |c| ids.into_iter().try_for_each(|id| c.restore(id)), "Put back");
    }

    fn confirm_erase(self: &Rc<Self>) {
        let chosen = self.selected();
        if chosen.is_empty() || self.place.get() != Place::Trash {
            return;
        }
        let heading = if chosen.len() == 1 { format!("Delete “{}” forever?", chosen[0].entry.name) } else { format!("Delete {} items forever?", chosen.len()) };
        let ids: Vec<String> = chosen.into_iter().map(|r| r.entry.id).collect();
        self.confirm(&heading, "You can't undo this.", "Delete Forever", move |f| {
            let ids = ids.clone();
            f.change(move |c| ids.into_iter().try_for_each(|id| c.erase(id).map(|_| ())), "Deleted");
        });
    }

    fn confirm_empty(self: &Rc<Self>) {
        self.confirm("Empty Trash?", "Everything in Trash is deleted for good. You can't undo this.", "Empty Trash", |f| {
            f.change(|c| c.empty_trash().map(|_| ()), "Trash emptied");
        });
    }

    fn leave(self: &Rc<Self>, row: Row) {
        let Some(share) = row.shared else { return };
        let heading = format!("Leave “{}”?", share.entry.name);
        let body = format!("It goes from your list. {} can share it again.", share.from);
        let id = share.share_id.clone();
        self.confirm(&heading, &body, "Leave", move |f| {
            let id = id.clone();
            f.change(move |c| c.leave_share(id), "");
        });
    }

    fn confirm(self: &Rc<Self>, heading: &str, body: &str, action: &str, then: impl Fn(&Rc<Files>) + 'static) {
        let Some(ui) = self.ui.upgrade() else { return };
        let dialog = adw::AlertDialog::new(Some(heading), Some(body));
        dialog.add_responses(&[("cancel", "Cancel"), ("go", action)]);
        dialog.set_response_appearance("go", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, r| {
            if r == "go" {
                if let Some(f) = weak.upgrade() {
                    then(&f);
                }
            }
        });
        dialog.present(Some(&ui.window));
    }

    /// A link anyone can open in a browser: made here (the key is after the #, never sent to VaultSpec), then copied.
    fn share_link(self: &Rc<Self>, entry: Entry) {
        let Some(ui) = self.ui.upgrade() else { return };
        let c = client(self);
        let id = entry.id.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let existing = gio::spawn_blocking(move || c.links().map(|all| all.into_iter().find(|l| l.node_id == id))).await;
            let Some(f) = weak.upgrade() else { return };
            match existing {
                Ok(Ok(Some(link))) => f.show_link(&entry, link.url, Some(link.id)),
                Ok(Ok(None)) => f.make_link(&entry),
                Ok(Err(e)) => ui.toast(&describe(&e)),
                Err(_) => {}
            }
        });
    }

    fn make_link(self: &Rc<Self>, entry: &Entry) {
        let Some(ui) = self.ui.upgrade() else { return };
        let dialog = adw::AlertDialog::new(
            Some(&format!("Share “{}” with a link", entry.name)),
            Some("Anyone with the link can open it in a browser. The key is in the part after #, which never reaches VaultSpec's servers."),
        );
        let password = adw::PasswordEntryRow::builder().title("Password (optional)").build();
        let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
        list.append(&password);
        dialog.set_extra_child(Some(&list));
        dialog.add_responses(&[("cancel", "Cancel"), ("make", "Create Link")]);
        dialog.set_response_appearance("make", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("make"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let entry = entry.clone();
        dialog.connect_response(None, move |_, r| {
            if r != "make" {
                return;
            }
            let Some(f) = weak.upgrade() else { return };
            let pass = Some(password.text().to_string()).filter(|p| !p.is_empty());
            let (c, id) = (client(&f), entry.id.clone());
            let entry = entry.clone();
            glib::spawn_future_local(async move {
                let made = gio::spawn_blocking(move || c.create_link(id, pass, None, None)).await;
                match made {
                    Ok(Ok(url)) => f.show_link(&entry, url, None),
                    Ok(Err(e)) => {
                        if let Some(ui) = f.ui.upgrade() {
                            ui.toast(&describe(&e));
                        }
                    }
                    Err(_) => {}
                }
            });
        });
        dialog.present(Some(&ui.window));
    }

    fn show_link(self: &Rc<Self>, entry: &Entry, url: String, link_id: Option<String>) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.window.clipboard().set_text(&url);
        let dialog = adw::AlertDialog::new(Some(&format!("Link to “{}”", entry.name)), Some("Copied. Anyone with this link can open it."));
        let field = gtk::Entry::builder().text(&url).editable(false).build();
        dialog.set_extra_child(Some(&field));
        let mut responses = vec![("done", "Done"), ("copy", "Copy Again")];
        if link_id.is_some() {
            responses.insert(0, ("remove", "Remove Link"));
        }
        dialog.add_responses(&responses);
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("done");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, r| {
            let Some(f) = weak.upgrade() else { return };
            match r {
                "copy" => {
                    if let Some(ui) = f.ui.upgrade() {
                        ui.window.clipboard().set_text(&url);
                        ui.toast("Link copied");
                    }
                }
                "remove" => {
                    if let Some(id) = link_id.clone() {
                        f.change(move |c| c.remove_link(id), "Link removed");
                    }
                }
                _ => {}
            }
        });
        dialog.present(Some(&ui.window));
    }
}

fn launch(path: &Path) {
    let file = gio::File::for_path(path);
    if gio::AppInfo::launch_default_for_uri(&file.uri(), None::<&gio::AppLaunchContext>).is_err() {
        if let Some(ui) = crate::ui() {
            ui.toast("No app on this computer opens that kind of file.");
        }
    }
}
