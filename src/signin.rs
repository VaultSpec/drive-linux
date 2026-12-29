//! Signing in with a VaultSpec account, then the second step: approve on the phone (VaultSpec Authenticator shows
//! three numbers and you tap the one shown here), or an authenticator or recovery code.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};

use crate::Ui;
use crate::cloud::{Approval, CloudError, Pending, SignIn, SignedIn};
use crate::session::{Drive, OpenError};

fn page(content: &gtk::Widget) -> gtk::Widget {
    let clamp = adw::Clamp::builder().maximum_size(400).child(content).margin_top(24).margin_bottom(24).margin_start(24).margin_end(24).build();
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).vexpand(true).build();
    let header = adw::HeaderBar::builder().show_title(false).build();
    let menu = gio::Menu::new();
    menu.append(Some("About VaultSpec Drive"), Some("app.about"));
    menu.append(Some("Quit"), Some("app.quit"));
    header.pack_end(&gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).build());
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&scroll));
    view.upcast()
}

fn column() -> gtk::Box {
    gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).valign(gtk::Align::Center).vexpand(true).build()
}

fn title(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).css_classes(["title-1"]).wrap(true).justify(gtk::Justification::Center).build()
}

fn body(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).css_classes(["dim-label"]).wrap(true).justify(gtk::Justification::Center).build()
}

fn problem_label() -> gtk::Label {
    gtk::Label::builder().css_classes(["error"]).wrap(true).justify(gtk::Justification::Center).visible(false).build()
}

fn say(label: &gtk::Label, text: &str) {
    label.set_label(text);
    label.set_visible(!text.is_empty());
}

pub fn show(ui: &Rc<Ui>) {
    let col = column();
    let logo = gtk::Image::builder().icon_name(crate::APP_ID).pixel_size(96).build();
    col.append(&logo);
    col.append(&title("VaultSpec Drive"));
    col.append(&body("Your files, encrypted on this computer before they're stored."));

    let fields = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    let name = adw::EntryRow::builder().title("Username or VaultSpec address").build();
    name.set_input_purpose(gtk::InputPurpose::Email);
    if let Some(a) = crate::store::account() {
        name.set_text(&a.name());
    }
    let password = adw::PasswordEntryRow::builder().title("Password").build();
    fields.append(&name);
    fields.append(&password);
    col.append(&fields);

    let problem = problem_label();
    col.append(&problem);
    let button = gtk::Button::builder().label("Sign In").css_classes(["pill", "suggested-action"]).halign(gtk::Align::Center).sensitive(false).build();
    col.append(&button);
    let create = gtk::LinkButton::builder().label("Create a VaultSpec account").uri(format!("{}/signup", crate::session::WEB)).build();
    col.append(&create);

    let ready = {
        let (name, password, button) = (name.clone(), password.clone(), button.clone());
        move || button.set_sensitive(!name.text().trim().is_empty() && !password.text().is_empty())
    };
    let r = ready.clone();
    name.connect_changed(move |_| r());
    let r = ready.clone();
    password.connect_changed(move |_| r());

    let go = {
        let (ui, name, password, button, problem) = (ui.clone(), name.clone(), password.clone(), button.clone(), problem.clone());
        move || {
            if !button.is_sensitive() {
                return;
            }
            say(&problem, "");
            button.set_sensitive(false);
            button.set_label("Signing in…");
            let (n, p) = (name.text().trim().to_string(), password.text().to_string());
            let cloud = ui.cloud.clone();
            let (ui, button, problem, password) = (ui.clone(), button.clone(), problem.clone(), password.clone());
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || cloud.sign_in(&n, &p)).await;
                button.set_label("Sign In");
                button.set_sensitive(true);
                match result {
                    Ok(Ok(SignIn::Done(signed_in))) => {
                        password.set_text("");
                        finish(&ui, signed_in);
                    }
                    Ok(Ok(SignIn::SecondStep(pending))) => {
                        password.set_text("");
                        ask_phone(&ui, Arc::new(pending));
                    }
                    Ok(Ok(SignIn::WrongPassword)) => say(&problem, "That username and password don't match."),
                    Ok(Err(e)) => say(&problem, &e.to_string()),
                    Err(_) => say(&problem, "Something went wrong. Try again."),
                }
            });
        }
    };
    let g = go.clone();
    button.connect_clicked(move |_| g());
    let g = go.clone();
    password.connect_entry_activated(move |_| g());
    let p = password.clone();
    name.connect_entry_activated(move |_| {
        p.grab_focus();
    });
    ui.set_page(&page(&col.upcast()));
    if name.text().is_empty() { name.grab_focus() } else { password.grab_focus() };
}

/// Asks the phone first; with no phone set up for it, the code instead.
fn ask_phone(ui: &Rc<Ui>, pending: Arc<Pending>) {
    let cloud = ui.cloud.clone();
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let p = pending.clone();
        match gio::spawn_blocking(move || cloud.ask_phone(&p)).await {
            Ok(Ok(Some(approval))) => approve(&ui, pending, approval),
            _ => code(&ui, pending),
        }
    });
}

fn approve(ui: &Rc<Ui>, pending: Arc<Pending>, approval: Approval) {
    let col = column();
    col.append(&gtk::Image::builder().icon_name("phone-symbolic").pixel_size(56).css_classes(["accent"]).build());
    col.append(&title("Approve on your phone"));
    col.append(&body("Open VaultSpec Authenticator and tap this number."));
    let number = gtk::Label::builder().label(approval.number.to_string()).css_classes(["approval-number"]).halign(gtk::Align::Center).build();
    col.append(&number);
    let waiting = gtk::Label::builder().css_classes(["dim-label", "numeric"]).build();
    col.append(&waiting);
    let problem = problem_label();
    col.append(&problem);
    let again = gtk::Button::builder().label("Send a New Request").css_classes(["pill"]).halign(gtk::Align::Center).visible(false).build();
    col.append(&again);
    let use_code = gtk::Button::builder().label("Use a code instead").css_classes(["flat"]).halign(gtk::Align::Center).build();
    col.append(&use_code);
    ui.set_page(&page(&col.upcast()));

    let stop = Rc::new(std::cell::Cell::new(false));
    {
        let (ui, pending, stop) = (ui.clone(), pending.clone(), stop.clone());
        use_code.connect_clicked(move |_| {
            stop.set(true);
            code(&ui, pending.clone());
        });
    }
    {
        let (ui, pending, stop) = (ui.clone(), pending.clone(), stop.clone());
        again.connect_clicked(move |_| {
            stop.set(true);
            ask_phone(&ui, pending.clone());
        });
    }
    let deadline = Instant::now() + Duration::from_secs(approval.expires_in as u64);
    let approval = Arc::new(approval);
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        loop {
            if stop.get() {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now()).as_secs();
            if left == 0 {
                waiting.set_label("The request ran out.");
                again.set_visible(true);
                return;
            }
            waiting.set_label(&format!("Waiting · {}:{:02}", left / 60, left % 60));
            glib::timeout_future(Duration::from_secs(2)).await;
            if stop.get() {
                return;
            }
            let (cloud, p, a) = (ui.cloud.clone(), pending.clone(), approval.clone());
            let answer = gio::spawn_blocking(move || -> Result<Option<SignedIn>, CloudError> {
                if cloud.phone_approved(&p, &a)? { cloud.complete(&p, &a.poll_token).map(Some) } else { Ok(None) }
            })
            .await;
            match answer {
                Ok(Ok(Some(signed_in))) => {
                    finish(&ui, signed_in);
                    return;
                }
                Ok(Ok(None)) | Ok(Err(CloudError::Offline)) => continue,
                Ok(Err(e)) => {
                    say(&problem, &e.to_string());
                    again.set_visible(true);
                    return;
                }
                Err(_) => return,
            }
        }
    });
}

fn code(ui: &Rc<Ui>, pending: Arc<Pending>) {
    let col = column();
    col.append(&gtk::Image::builder().icon_name("security-high-symbolic").pixel_size(56).css_classes(["accent"]).build());
    col.append(&title("Two-step sign-in"));
    col.append(&body("Enter the code from VaultSpec Authenticator, or a recovery code."));
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    let entry = adw::EntryRow::builder().title("Code").build();
    entry.set_input_purpose(gtk::InputPurpose::FreeForm);
    list.append(&entry);
    col.append(&list);
    let problem = problem_label();
    col.append(&problem);
    let button = gtk::Button::builder().label("Continue").css_classes(["pill", "suggested-action"]).halign(gtk::Align::Center).sensitive(false).build();
    col.append(&button);
    let back = gtk::Button::builder().label("Back").css_classes(["flat"]).halign(gtk::Align::Center).build();
    col.append(&back);
    {
        let ui = ui.clone();
        back.connect_clicked(move |_| show(&ui));
    }
    {
        let button = button.clone();
        entry.connect_changed(move |e| button.set_sensitive(e.text().chars().filter(|c| !c.is_whitespace()).count() >= 6));
    }
    let go = {
        let (ui, entry, button, problem) = (ui.clone(), entry.clone(), button.clone(), problem.clone());
        move || {
            if !button.is_sensitive() {
                return;
            }
            button.set_sensitive(false);
            say(&problem, "");
            let (cloud, p, c) = (ui.cloud.clone(), pending.clone(), entry.text().to_string());
            let (ui, button, problem) = (ui.clone(), button.clone(), problem.clone());
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || cloud.complete(&p, &c)).await;
                button.set_sensitive(true);
                match result {
                    Ok(Ok(signed_in)) => finish(&ui, signed_in),
                    Ok(Err(CloudError::Server { status: 400 | 401, .. })) => say(&problem, "That code didn't work. Check it and try again."),
                    Ok(Err(e)) => say(&problem, &e.to_string()),
                    Err(_) => say(&problem, "Something went wrong. Try again."),
                }
            });
        }
    };
    let g = go.clone();
    button.connect_clicked(move |_| g());
    entry.connect_entry_activated(move |_| go());
    ui.set_page(&page(&col.upcast()));
    entry.grab_focus();
}

/// Signed in: the drive and Mail keys (made the first time), stored in the keyring, then the drive.
fn finish(ui: &Rc<Ui>, signed_in: SignedIn) {
    let spinner = adw::StatusPage::builder().title("Opening your drive…").child(&gtk::Spinner::builder().spinning(true).build()).build();
    ui.set_page(&spinner);
    let cloud = ui.cloud.clone();
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        match gio::spawn_blocking(move || Drive::start(&cloud, signed_in)).await {
            Ok(Ok(drive)) => ui.opened(drive),
            Ok(Err(e)) => {
                show(&ui);
                ui.toast(&e.to_string());
                if matches!(e, OpenError::SignedOut) {
                    crate::store::erase_all();
                }
            }
            Err(_) => show(&ui),
        }
    });
}
