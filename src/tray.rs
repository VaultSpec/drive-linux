//! The tray icon, as a StatusNotifierItem with a com.canonical.dbusmenu menu: what KDE, XFCE, Cinnamon, MATE, LXQt
//! and GNOME (with the AppIndicator extension) show. The same as Pass for Linux, with Drive's menu: the sync status,
//! the folder, the window, and quitting.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::gio;
use gtk::glib::{self, Variant, VariantDict, VariantTy};
use gtk::prelude::*;

use crate::Ui;

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";

const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
  <property name="Category" type="s" access="read"/>
  <property name="Id" type="s" access="read"/>
  <property name="Title" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="WindowId" type="i" access="read"/>
  <property name="IconName" type="s" access="read"/>
  <property name="IconThemePath" type="s" access="read"/>
  <property name="ItemIsMenu" type="b" access="read"/>
  <property name="Menu" type="o" access="read"/>
  <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
  <method name="Activate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
  <method name="SecondaryActivate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
  <method name="ContextMenu"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
  <method name="Scroll"><arg name="delta" type="i" direction="in"/><arg name="orientation" type="s" direction="in"/></method>
  <signal name="NewTitle"/><signal name="NewIcon"/><signal name="NewToolTip"/>
  <signal name="NewStatus"><arg name="status" type="s"/></signal>
</interface></node>"#;

const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
  <property name="Version" type="u" access="read"/>
  <property name="TextDirection" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="IconThemePath" type="as" access="read"/>
  <method name="GetLayout">
    <arg name="parentId" type="i" direction="in"/><arg name="recursionDepth" type="i" direction="in"/>
    <arg name="propertyNames" type="as" direction="in"/>
    <arg name="revision" type="u" direction="out"/><arg name="layout" type="(ia{sv}av)" direction="out"/>
  </method>
  <method name="GetGroupProperties">
    <arg name="ids" type="ai" direction="in"/><arg name="propertyNames" type="as" direction="in"/>
    <arg name="properties" type="a(ia{sv})" direction="out"/>
  </method>
  <method name="GetProperty">
    <arg name="id" type="i" direction="in"/><arg name="name" type="s" direction="in"/><arg name="value" type="v" direction="out"/>
  </method>
  <method name="Event">
    <arg name="id" type="i" direction="in"/><arg name="eventId" type="s" direction="in"/>
    <arg name="data" type="v" direction="in"/><arg name="timestamp" type="u" direction="in"/>
  </method>
  <method name="EventGroup">
    <arg name="events" type="a(isvu)" direction="in"/><arg name="idErrors" type="ai" direction="out"/>
  </method>
  <method name="AboutToShow"><arg name="id" type="i" direction="in"/><arg name="needUpdate" type="b" direction="out"/></method>
  <method name="AboutToShowGroup">
    <arg name="ids" type="ai" direction="in"/><arg name="updatesNeeded" type="ai" direction="out"/><arg name="idErrors" type="ai" direction="out"/>
  </method>
  <signal name="ItemsPropertiesUpdated">
    <arg name="updatedProps" type="a(ia{sv})"/><arg name="removedProps" type="a(ias)"/>
  </signal>
  <signal name="LayoutUpdated"><arg name="revision" type="u"/><arg name="parent" type="i"/></signal>
  <signal name="ItemActivationRequested"><arg name="id" type="i"/><arg name="timestamp" type="u"/></signal>
</interface></node>"#;

#[derive(Clone)]
enum Do {
    Nothing,
    Open,
    OpenFolder,
    SyncNow,
    Preferences,
    Quit,
}

/// One menu entry; id 0 is the root.
struct Entry {
    label: String,
    enabled: bool,
    separator: bool,
    children: Vec<usize>,
    run: Do,
}

pub struct Tray {
    ui: Weak<Ui>,
    conn: gio::DBusConnection,
    entries: RefCell<Vec<Entry>>,
    revision: Cell<u32>,
    registrations: RefCell<Vec<gio::RegistrationId>>,
    owner: RefCell<Option<gio::OwnerId>>,
    watcher: RefCell<Option<Box<dyn FnOnce()>>>,
    /// A panel is showing the icon.
    panel: Cell<bool>,
}

fn props(e: &Entry) -> Variant {
    let d = VariantDict::new(None);
    if e.separator {
        d.insert("type", "separator");
    } else {
        // Underscores are mnemonics in dbusmenu
        d.insert("label", e.label.replace('_', "__"));
        if !e.enabled {
            d.insert("enabled", false);
        }
        if !e.children.is_empty() {
            d.insert("children-display", "submenu");
        }
    }
    d.end()
}

impl Tray {
    /// Whether the icon is on screen, so closing the window can leave Drive running.
    pub fn shown(&self) -> bool {
        self.panel.get()
    }

    fn rebuild(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut entries: Vec<Entry> = vec![Entry { label: String::new(), enabled: true, separator: false, children: vec![], run: Do::Nothing }];
        let push = |entries: &mut Vec<Entry>, label: &str, enabled: bool, run: Do| {
            entries.push(Entry { label: label.into(), enabled, separator: false, children: vec![], run });
            let id = entries.len() - 1;
            entries[0].children.push(id);
        };
        let sep = |entries: &mut Vec<Entry>| {
            entries.push(Entry { label: String::new(), enabled: true, separator: true, children: vec![], run: Do::Nothing });
            let id = entries.len() - 1;
            entries[0].children.push(id);
        };
        let open = ui.drive.borrow().clone();
        let who = open.as_ref().map(|d| d.account.name()).unwrap_or_else(|| "Not signed in".into());
        push(&mut entries, &who, false, Do::Nothing);
        let syncing = ui.syncer.borrow().is_some();
        if open.is_some() {
            let status = ui.status.borrow().as_ref().map(|s| s.text()).unwrap_or_else(|| "Sync folder off".into());
            push(&mut entries, &status, false, Do::Nothing);
        }
        sep(&mut entries);
        push(&mut entries, "Open VaultSpec Drive", true, Do::Open);
        if syncing {
            push(&mut entries, "Open Sync Folder", true, Do::OpenFolder);
            push(&mut entries, "Sync Now", true, Do::SyncNow);
        }
        sep(&mut entries);
        push(&mut entries, "Preferences…", open.is_some(), Do::Preferences);
        push(&mut entries, "Quit VaultSpec Drive", true, Do::Quit);
        *self.entries.borrow_mut() = entries;
    }

    fn layout(&self, id: usize, depth: i32) -> Variant {
        let (p, kids) = match self.entries.borrow().get(id) {
            Some(e) => (props(e), e.children.clone()),
            None => (VariantDict::new(None).end(), vec![]),
        };
        let children: Vec<Variant> = if depth == 0 { vec![] } else { kids.into_iter().map(|c| Variant::from_variant(&self.layout(c, depth - 1))).collect() };
        Variant::tuple_from_iter([(id as i32).to_variant(), p, Variant::array_from_iter_with_type(VariantTy::VARIANT, children)])
    }

    /// The status changed: send the new menu.
    pub fn update(&self) {
        self.rebuild();
        self.revision.set(self.revision.get() + 1);
        let _ = self.conn.emit_signal(None, MENU_PATH, "com.canonical.dbusmenu", "LayoutUpdated", Some(&(self.revision.get(), 0i32).to_variant()));
    }

    fn run(&self, id: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        let what = self.entries.borrow().get(id as usize).map(|e| e.run.clone());
        match what {
            Some(Do::Open) => ui.present(),
            Some(Do::OpenFolder) => ui.open_sync_folder(),
            Some(Do::SyncNow) => ui.sync_now(),
            Some(Do::Preferences) => {
                ui.present();
                crate::prefs::show(&ui);
            }
            Some(Do::Quit) => ui.app.activate_action("quit", None),
            _ => {}
        }
    }

    fn register(self: &Rc<Self>) -> Result<(), glib::Error> {
        let item_info = gio::DBusNodeInfo::for_xml(ITEM_XML)?.lookup_interface("org.kde.StatusNotifierItem").expect("interface");
        let menu_info = gio::DBusNodeInfo::for_xml(MENU_XML)?.lookup_interface("com.canonical.dbusmenu").expect("interface");
        let weak = Rc::downgrade(self);
        let item = self
            .conn
            .register_object(ITEM_PATH, &item_info)
            .method_call(move |_, _, _, _, method, _, invocation| {
                if let Some(t) = weak.upgrade() {
                    if let Some(ui) = t.ui.upgrade() {
                        match method {
                            // A left click opens the window (or puts it away); the middle button opens the sync folder
                            "Activate" => {
                                if ui.window.is_visible() && ui.window.is_active() {
                                    ui.window.close();
                                } else {
                                    ui.present();
                                }
                            }
                            "SecondaryActivate" => ui.open_sync_folder(),
                            _ => {}
                        }
                    }
                }
                invocation.return_value(None);
            })
            .property(|_, _, _, _, name| match name {
                "Category" => "ApplicationStatus".to_variant(),
                "Id" => "vaultspec-drive".to_variant(),
                "Title" => "VaultSpec Drive".to_variant(),
                "Status" => "Active".to_variant(),
                "WindowId" => 0i32.to_variant(),
                "IconName" => "me.vaultspec.Drive".to_variant(),
                "IconThemePath" => "".to_variant(),
                "ItemIsMenu" => false.to_variant(),
                "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH.to_string()).expect("path").to_variant(),
                "ToolTip" => ("me.vaultspec.Drive", Vec::<(i32, i32, Vec<u8>)>::new(), "VaultSpec Drive", "").to_variant(),
                _ => "".to_variant(),
            })
            .build()?;
        let weak = Rc::downgrade(self);
        let menu = self
            .conn
            .register_object(MENU_PATH, &menu_info)
            .method_call(move |_, _, _, _, method, params, invocation| {
                let Some(t) = weak.upgrade() else { return invocation.return_value(None) };
                match method {
                    "GetLayout" => {
                        let (parent, depth, _): (i32, i32, Vec<String>) = params.get().unwrap_or((0, -1, vec![]));
                        let layout = t.layout(parent.max(0) as usize, if depth < 0 { 64 } else { depth });
                        invocation.return_value(Some(&Variant::tuple_from_iter([t.revision.get().to_variant(), layout])));
                    }
                    "GetGroupProperties" => {
                        let (ids, _): (Vec<i32>, Vec<String>) = params.get().unwrap_or_default();
                        let entries = t.entries.borrow();
                        let all: Vec<i32> = if ids.is_empty() { (0..entries.len() as i32).collect() } else { ids };
                        let out: Vec<Variant> = all.iter().filter_map(|i| entries.get(*i as usize).map(|e| Variant::tuple_from_iter([i.to_variant(), props(e)]))).collect();
                        let array = Variant::array_from_iter_with_type(VariantTy::new("(ia{sv})").expect("type"), out);
                        invocation.return_value(Some(&Variant::tuple_from_iter([array])));
                    }
                    "GetProperty" => {
                        let (id, name): (i32, String) = params.get().unwrap_or_default();
                        let value = t.entries.borrow().get(id as usize).and_then(|e| VariantDict::new(Some(&props(e))).lookup_value(&name, None)).unwrap_or_else(|| "".to_variant());
                        invocation.return_value(Some(&Variant::tuple_from_iter([Variant::from_variant(&value)])));
                    }
                    "Event" => {
                        let id = params.child_value(0).get::<i32>().unwrap_or(-1);
                        let event = params.child_value(1).get::<String>().unwrap_or_default();
                        invocation.return_value(None);
                        if event == "clicked" {
                            t.run(id);
                        }
                    }
                    "EventGroup" => {
                        let events = params.child_value(0);
                        invocation.return_value(Some(&(Vec::<i32>::new(),).to_variant()));
                        for e in events.iter() {
                            if e.child_value(1).get::<String>().as_deref() == Some("clicked") {
                                t.run(e.child_value(0).get::<i32>().unwrap_or(-1));
                            }
                        }
                    }
                    "AboutToShow" => {
                        // The menu is about to open: bring the status up to date
                        t.update();
                        invocation.return_value(Some(&(false,).to_variant()));
                    }
                    "AboutToShowGroup" => invocation.return_value(Some(&(Vec::<i32>::new(), Vec::<i32>::new()).to_variant())),
                    _ => invocation.return_value(None),
                }
            })
            .property(|_, _, _, _, name| match name {
                "Version" => 3u32.to_variant(),
                "TextDirection" => "ltr".to_variant(),
                "Status" => "normal".to_variant(),
                "IconThemePath" => Vec::<String>::new().to_variant(),
                _ => "".to_variant(),
            })
            .build()?;
        *self.registrations.borrow_mut() = vec![item, menu];
        Ok(())
    }

    /// Tells the panel's StatusNotifierWatcher about the icon, now and whenever a panel (re)starts.
    fn announce(self: &Rc<Self>, name: String) {
        let (shown, gone) = (Rc::downgrade(self), Rc::downgrade(self));
        let watch = gio::bus_watch_name_on_connection(
            &self.conn,
            "org.kde.StatusNotifierWatcher",
            gio::BusNameWatcherFlags::NONE,
            move |conn, _, _| {
                // A panel shows the icon: closing the window can leave Drive syncing there
                if let Some(t) = shown.upgrade() {
                    t.panel.set(true);
                }
                conn.call(
                    Some("org.kde.StatusNotifierWatcher"),
                    "/StatusNotifierWatcher",
                    "org.kde.StatusNotifierWatcher",
                    "RegisterStatusNotifierItem",
                    Some(&(name.as_str(),).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    -1,
                    None::<&gio::Cancellable>,
                    |_| {},
                );
            },
            move |_, _| {
                // No panel to come back from: closing the window quits
                if let Some(t) = gone.upgrade() {
                    t.panel.set(false);
                }
            },
        );
        *self.watcher.borrow_mut() = Some(Box::new(move || gio::bus_unwatch_name(watch)));
    }

    fn remove(&self) {
        for id in self.registrations.borrow_mut().drain(..) {
            let _ = self.conn.unregister_object(id);
        }
        if let Some(stop) = self.watcher.borrow_mut().take() {
            stop();
        }
        if let Some(o) = self.owner.borrow_mut().take() {
            gio::bus_unown_name(o);
        }
    }
}

/// Puts the icon in the tray, or takes it away, as Preferences say.
pub fn apply(ui: &Rc<Ui>) {
    let want = crate::store::prefs().tray;
    let current = ui.tray.borrow().clone();
    match (want, current) {
        (true, Some(t)) => t.update(),
        (true, None) => {
            let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>) else { return };
            let tray = Rc::new(Tray {
                ui: Rc::downgrade(ui),
                conn: conn.clone(),
                entries: RefCell::default(),
                revision: Cell::new(1),
                registrations: RefCell::default(),
                owner: RefCell::default(),
                watcher: RefCell::default(),
                panel: Cell::new(false),
            });
            tray.rebuild();
            if tray.register().is_err() {
                return;
            }
            let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
            let owner = gio::bus_own_name_on_connection(&conn, &name, gio::BusNameOwnerFlags::NONE, |_, _| {}, |_, _| {});
            *tray.owner.borrow_mut() = Some(owner);
            tray.announce(name);
            *ui.tray.borrow_mut() = Some(tray);
        }
        (false, Some(t)) => {
            t.remove();
            *ui.tray.borrow_mut() = None;
        }
        (false, None) => {}
    }
}
