//! The password manager (Cmd+Opt+F): passwords kept in the macOS Keychain
//! under an account name, picked from a panel and typed into the session.
//!
//! Nothing secret is ever written to Zero's own files, to the log or to the
//! clipboard. A password lives in memory only between being read from the
//! Keychain and being sent to the terminal, or while it is being typed into
//! the panel, and is wiped afterwards. Opening the panel asks macOS to
//! authenticate the user (Touch ID or the login password) unless that is
//! turned off, and entering a password into a terminal where no program is
//! reading one (so it would be shown, or run as a command) takes a second
//! Return.

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme::{self, mix};

/// The Keychain service the passwords are filed under.
pub const SERVICE: &str = "Zero Password Manager";
const MAX_NAME: usize = 64;
const MAX_SECRET: usize = 256;

/// The service name in use: `ZERO_KEYCHAIN_SERVICE` files passwords
/// elsewhere, which keeps tests away from the real ones.
pub fn service() -> String {
    std::env::var("ZERO_KEYCHAIN_SERVICE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| SERVICE.to_string())
}

/// A password in memory: wiped when dropped, and never printed.
#[derive(Default, Clone, PartialEq)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Secret {
        Secret(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, text: &str) {
        let room = MAX_SECRET.saturating_sub(self.len());
        // Grow once, so earlier copies are not left behind by reallocation.
        if self.0.capacity() == 0 {
            self.0.reserve_exact(MAX_SECRET * 4);
        }
        self.0.extend(text.chars().filter(|c| !c.is_control()).take(room));
    }

    fn pop(&mut self) {
        if let Some(c) = self.0.pop() {
            // The removed bytes are still in the buffer: overwrite them.
            let (len, n) = (self.0.len(), c.len_utf8());
            let spare = self.0.as_mut_vec_spare(len, n);
            wipe(spare);
        }
    }

    pub fn clear(&mut self) {
        wipe(unsafe { self.0.as_bytes_mut() });
        self.0.clear();
    }
}

trait Spare {
    fn as_mut_vec_spare(&mut self, at: usize, n: usize) -> &mut [u8];
}

impl Spare for String {
    /// The `n` bytes just past the string's end, within its capacity.
    fn as_mut_vec_spare(&mut self, at: usize, n: usize) -> &mut [u8] {
        debug_assert!(at + n <= self.capacity());
        // Safety: the bytes are inside the allocation and were initialised
        // (they held the character just popped).
        unsafe { std::slice::from_raw_parts_mut(self.as_mut_vec().as_mut_ptr().add(at), n) }
    }
}

/// Overwrite bytes in a way the compiler will not optimise away.
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.clear();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret({} chars)", self.len())
    }
}

/// An account name as it is stored: one line, trimmed, bounded.
pub fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    name.trim().to_string()
}

// ---- the keychain ----------------------------------------------------------

#[cfg(target_os = "macos")]
pub mod keychain {
    use super::{service, Secret};
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const NOT_FOUND: i32 = -25300;

    fn explain(e: security_framework::base::Error) -> String {
        match e.code() {
            -128 => "Keychain access was cancelled.".to_string(),
            -25293 => "The Keychain refused: wrong password or access denied.".to_string(),
            -25308 => "The Keychain is locked and could not ask to be unlocked.".to_string(),
            NOT_FOUND => "That password is no longer in the Keychain.".to_string(),
            code => format!("Keychain error {code}: {}", e.message().unwrap_or_default()),
        }
    }

    /// The names of the saved accounts, sorted. Reading names never
    /// reveals a password.
    pub fn accounts() -> Result<Vec<String>, String> {
        let found = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(&service())
            .load_attributes(true)
            .limit(Limit::All)
            .search();
        let found = match found {
            Ok(found) => found,
            Err(e) if e.code() == NOT_FOUND => return Ok(Vec::new()),
            Err(e) => return Err(explain(e)),
        };
        let mut names: Vec<String> =
            found.iter().filter_map(|item| item.simplify_dict()).filter_map(|mut attrs| attrs.remove("acct")).collect();
        names.sort_by_key(|name| name.to_lowercase());
        names.dedup();
        Ok(names)
    }

    pub fn get(name: &str) -> Result<Secret, String> {
        let mut bytes = get_generic_password(&service(), name).map_err(explain)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        super::wipe(&mut bytes);
        Ok(Secret::new(text))
    }

    /// Save a password, in place of one already under that name.
    pub fn set(name: &str, secret: &Secret) -> Result<(), String> {
        set_generic_password(&service(), name, secret.expose().as_bytes()).map_err(explain)
    }

    pub fn delete(name: &str) -> Result<(), String> {
        match delete_generic_password(&service(), name) {
            Err(e) if e.code() != NOT_FOUND => Err(explain(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub mod keychain {
    use super::Secret;

    const NEEDS: &str = "The password manager needs the macOS Keychain.";

    pub fn accounts() -> Result<Vec<String>, String> {
        Err(NEEDS.to_string())
    }
    pub fn get(_name: &str) -> Result<Secret, String> {
        Err(NEEDS.to_string())
    }
    pub fn set(_name: &str, _secret: &Secret) -> Result<(), String> {
        Err(NEEDS.to_string())
    }
    pub fn delete(_name: &str) -> Result<(), String> {
        Err(NEEDS.to_string())
    }
}

// ---- authentication --------------------------------------------------------

/// Ask macOS to authenticate the user (Touch ID, Apple Watch or the login
/// password) and call `done` with the outcome, from another thread.
/// Returns false if no prompt could be shown at all.
#[cfg(target_os = "macos")]
pub fn authenticate(done: impl Fn(bool) + Send + 'static) -> bool {
    use block2::RcBlock;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};

    #[link(name = "LocalAuthentication", kind = "framework")]
    extern "C" {}

    /// LAPolicyDeviceOwnerAuthentication: biometrics, or the password.
    const POLICY: isize = 2;

    struct Context(*mut AnyObject);
    // Safety: an LAContext may be used from any thread; this one is only
    // released, once, by the reply.
    unsafe impl Send for Context {}
    impl Context {
        fn release(&self) {
            unsafe {
                let _: () = msg_send![self.0, release];
            }
        }
    }

    unsafe {
        let context: *mut AnyObject = msg_send![class!(LAContext), new];
        if context.is_null() {
            return false;
        }
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let able: Bool = msg_send![context, canEvaluatePolicy: POLICY, error: &mut error];
        if !able.as_bool() {
            let _: () = msg_send![context, release];
            return false;
        }
        let reason: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c"open the password manager".as_ptr()];
        let held = Context(context);
        let reply = RcBlock::new(move |ok: Bool, _error: *mut AnyObject| {
            done(ok.as_bool());
            held.release();
        });
        let _: () = msg_send![context, evaluatePolicy: POLICY, localizedReason: reason, reply: &*reply];
        true
    }
}

#[cfg(not(target_os = "macos"))]
pub fn authenticate(_done: impl Fn(bool) + Send + 'static) -> bool {
    false
}

// ---- the panel -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stage {
    /// Pick an account; typing narrows the list.
    List,
    /// Name a new account.
    Name,
    /// Type its password (or a new one for an existing account).
    Secret,
}

/// What the panel asks the window to do.
#[derive(Clone, PartialEq, Debug)]
pub enum Request {
    /// Type the account's password into the session, with Return after it
    /// unless `newline` is off.
    Enter { name: String, newline: bool },
    Save { name: String, secret: Secret },
    Delete(String),
}

pub struct Panel {
    pub accounts: Vec<String>,
    pub filter: String,
    /// An index into `visible()`.
    pub selected: usize,
    pub stage: Stage,
    pub name: String,
    pub secret: Secret,
    /// The terminal is echoing, and Return was pressed once already.
    pub warned: bool,
    /// Cmd+Backspace was pressed once already.
    pub deleting: bool,
    /// Something that went wrong, shown in place of the hints.
    pub error: Option<String>,
}

impl Panel {
    pub fn new(accounts: Vec<String>) -> Panel {
        Panel {
            accounts,
            filter: String::new(),
            selected: 0,
            stage: Stage::List,
            name: String::new(),
            secret: Secret::default(),
            warned: false,
            deleting: false,
            error: None,
        }
    }

    /// The accounts matching what has been typed.
    pub fn visible(&self) -> Vec<&str> {
        let wanted = self.filter.to_lowercase();
        self.accounts.iter().map(String::as_str).filter(|name| name.to_lowercase().contains(&wanted)).collect()
    }

    pub fn chosen(&self) -> Option<&str> {
        self.visible().get(self.selected).copied()
    }

    /// Anything but a repeat of the key takes back a pending confirmation.
    fn settle(&mut self) {
        self.warned = false;
        self.deleting = false;
        self.error = None;
    }

    /// The list changed (after saving or deleting): keep the place.
    pub fn set_accounts(&mut self, accounts: Vec<String>, select: Option<&str>) {
        self.accounts = accounts;
        let visible = self.visible();
        let at = select.and_then(|name| visible.iter().position(|v| *v == name));
        self.selected = at.unwrap_or(self.selected).min(visible.len().saturating_sub(1));
    }

    pub fn push(&mut self, text: &str) {
        self.settle();
        match self.stage {
            Stage::List => {
                self.filter.extend(text.chars().filter(|c| !c.is_control()));
                self.filter = self.filter.chars().take(MAX_NAME).collect();
                self.selected = 0;
            }
            Stage::Name => {
                self.name.extend(text.chars().filter(|c| !c.is_control()));
                self.name = self.name.chars().take(MAX_NAME).collect();
            }
            Stage::Secret => self.secret.push(text),
        }
    }

    pub fn backspace(&mut self) {
        self.settle();
        match self.stage {
            Stage::List => {
                self.filter.pop();
                self.selected = 0;
            }
            Stage::Name => {
                self.name.pop();
            }
            Stage::Secret => self.secret.pop(),
        }
    }

    /// Empty the field being typed into.
    pub fn clear(&mut self) {
        self.settle();
        match self.stage {
            Stage::List => self.filter.clear(),
            Stage::Name => self.name.clear(),
            Stage::Secret => self.secret.clear(),
        }
    }

    pub fn step(&mut self, delta: isize) {
        self.settle();
        let count = self.visible().len() as isize;
        if self.stage == Stage::List && count > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
        }
    }

    /// Start adding an account.
    pub fn add(&mut self) {
        self.settle();
        self.stage = Stage::Name;
        self.name.clear();
        self.secret.clear();
    }

    /// Start replacing the selected account's password.
    pub fn edit(&mut self) {
        self.settle();
        if let Some(name) = self.chosen().map(str::to_string) {
            self.stage = Stage::Secret;
            self.name = name;
            self.secret.clear();
        }
    }

    /// Whether saving would replace a password.
    pub fn replaces(&self) -> bool {
        let name = clean_name(&self.name);
        self.accounts.iter().any(|existing| *existing == name)
    }

    /// Escape: back to the list, or false when the panel should close.
    pub fn cancel(&mut self) -> bool {
        let pending = self.warned || self.deleting;
        self.settle();
        if self.stage != Stage::List {
            self.stage = Stage::List;
            self.name.clear();
            self.secret.clear();
            return true;
        }
        pending
    }

    /// Return. `echoing` says no program is reading a password, so the
    /// terminal would show it: then the first Return only warns.
    pub fn accept(&mut self, echoing: bool, newline: bool) -> Option<Request> {
        match self.stage {
            Stage::List => {
                let name = self.chosen()?.to_string();
                if echoing && !self.warned {
                    self.settle();
                    self.warned = true;
                    return None;
                }
                self.settle();
                Some(Request::Enter { name, newline })
            }
            Stage::Name => {
                self.settle();
                self.name = clean_name(&self.name);
                if !self.name.is_empty() {
                    self.stage = Stage::Secret;
                }
                None
            }
            Stage::Secret => {
                self.settle();
                if self.secret.is_empty() {
                    return None;
                }
                let request = Request::Save { name: clean_name(&self.name), secret: std::mem::take(&mut self.secret) };
                self.stage = Stage::List;
                self.filter.clear();
                Some(request)
            }
        }
    }

    /// Cmd+Backspace: the second press deletes the selected account.
    pub fn delete(&mut self) -> Option<Request> {
        if self.stage != Stage::List {
            self.clear();
            return None;
        }
        let name = self.chosen()?.to_string();
        if !self.deleting {
            self.settle();
            self.deleting = true;
            return None;
        }
        self.settle();
        Some(Request::Delete(name))
    }

    /// What the bottom line says: a warning, or the keys.
    fn footer(&self) -> (String, bool) {
        if let Some(error) = &self.error {
            return (error.clone(), true);
        }
        if self.warned {
            return ("Nothing here is asking for a password. ↩ again to enter it anyway.".into(), true);
        }
        if self.deleting {
            let name = self.chosen().unwrap_or_default();
            return (format!("⌘⌫ again to delete “{name}” for good."), true);
        }
        let hint = match self.stage {
            Stage::List => "↩ Enter    ⌥↩ No Return    ⌘N New    ⌘E Change    ⌘⌫ Delete",
            Stage::Name => "↩ Next    esc Back",
            Stage::Secret => "↩ Save to Keychain    ⌘V Paste    esc Back",
        };
        (hint.to_string(), false)
    }
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub panel: Rect,
    count: usize,
    header: f32,
    field: f32,
    row_h: f32,
    scale: f32,
}

impl Geometry {
    pub fn new(width: f32, height: f32, panel: &Panel, scale: f32) -> Geometry {
        let row_h = (30.0 * scale).round();
        let header = (34.0 * scale).round();
        let footer = (30.0 * scale).round();
        let field = (40.0 * scale).round();
        let w = (520.0 * scale).round().min(width - 24.0 * scale).max(1.0);
        // At least one line: an empty list says so.
        let room = ((height * 0.8 - header - field - footer) / row_h).floor().max(1.0) as usize;
        let rows = if panel.stage == Stage::List { panel.visible().len().max(1) } else { 0 };
        let count = rows.min(room);
        let h = header + field + count as f32 * row_h + footer;
        let rect = Rect { x: ((width - w) / 2.0).round(), y: (height * 0.14).round(), w, h };
        Geometry { panel: rect, count, header, field, row_h, scale }
    }

    fn first(&self, selected: usize) -> usize {
        (selected + 1).saturating_sub(self.count)
    }

    fn row(&self, slot: usize) -> Rect {
        Rect {
            x: self.panel.x,
            y: self.panel.y + self.header + self.field + slot as f32 * self.row_h,
            w: self.panel.w,
            h: self.row_h,
        }
    }

    /// The account (an index into `visible()`) under a point.
    pub fn hit(&self, x: f32, y: f32, panel: &Panel) -> Option<usize> {
        if panel.stage != Stage::List {
            return None;
        }
        let slot = (0..self.count).find(|slot| self.row(*slot).contains(x, y))?;
        Some(slot + self.first(panel.selected)).filter(|i| *i < panel.visible().len())
    }
}

pub fn draw(gpu: &mut Gpu, out: &mut Vec<Inst>, geo: &Geometry, panel: &Panel, caret: bool) {
    let t = gpu.config.theme.clone();
    let s = geo.scale;
    let line = s.round().max(1.0);
    let bg = t.tab_bar();
    let dim = theme::rgba(t.tab_inactive_fg(), 1.0);
    let fg = theme::rgba(t.fg, 1.0);
    let pad = (14.0 * s).round();
    let rect = geo.panel;

    gpu.rect(out, rect.grow(line), theme::rgba(t.divider(), 1.0));
    gpu.rect(out, rect, theme::rgba(bg, 1.0));
    let title = match panel.stage {
        Stage::List => "Password Manager".to_string(),
        Stage::Name => "New Password: Account Name".to_string(),
        Stage::Secret if panel.replaces() => format!("Change Password for “{}”", panel.name),
        Stage::Secret => format!("Password for “{}”", panel.name),
    };
    gpu.ui_text(out, &title, rect.x + pad, rect.y + geo.header / 2.0, rect.w - 2.0 * pad, dim);
    gpu.rect(out, Rect { y: rect.y + geo.header - line, h: line, ..rect }, theme::rgba(t.divider(), 1.0));

    // The field: the search, the name, or the password as dots.
    let field = Rect {
        x: rect.x + pad,
        y: rect.y + geo.header + (6.0 * s).round(),
        w: rect.w - 2.0 * pad,
        h: geo.field - (12.0 * s).round(),
    };
    gpu.rect(out, field.grow(line), theme::rgba(t.accent(), 1.0));
    gpu.rect(out, field, theme::rgba(t.bg, 1.0));
    let inset = (8.0 * s).round();
    let center = field.y + field.h / 2.0;
    let room = (field.w - 2.0 * inset).max(0.0);
    let (text, placeholder) = match panel.stage {
        Stage::List => (panel.filter.clone(), "Search accounts"),
        Stage::Name => (panel.name.clone(), "For example: prod database, or me@server"),
        // Never the password itself: only how long it is.
        Stage::Secret => ("•".repeat(panel.secret.len().min(64)), "Password"),
    };
    let drawn = if text.is_empty() {
        gpu.ui_text(out, placeholder, field.x + inset, center, room, theme::rgba(t.tab_inactive_fg(), 0.6));
        0.0
    } else {
        gpu.ui_text(out, &text, field.x + inset, center, room, fg)
    };
    if caret {
        let h = (16.0 * s).round();
        gpu.rect(out, Rect { x: field.x + inset + drawn + line, y: (center - h / 2.0).round(), w: line, h }, fg);
    }

    if panel.stage == Stage::List {
        let visible = panel.visible();
        let first = geo.first(panel.selected);
        if visible.is_empty() && geo.count > 0 {
            let r = geo.row(0);
            let text = if panel.accounts.is_empty() { "No passwords saved yet: ⌘N adds one." } else { "No account matches." };
            gpu.ui_text(out, text, r.x + pad, r.y + r.h / 2.0, r.w - 2.0 * pad, dim);
        }
        for slot in 0..geo.count {
            let index = first + slot;
            let Some(name) = visible.get(index) else { break };
            let r = geo.row(slot);
            if index == panel.selected {
                gpu.rect(out, r, theme::rgba(mix(bg, t.accent(), 0.45), 1.0));
            }
            let dots = "••••••••";
            let dots_w = gpu.ui_text_width(dots);
            let dots_x = r.x + r.w - pad - dots_w;
            gpu.ui_text(out, dots, dots_x, r.y + r.h / 2.0, dots_w + 1.0, dim);
            gpu.ui_text(out, name, r.x + pad, r.y + r.h / 2.0, (dots_x - 2.0 * pad - r.x).max(0.0), fg);
        }
    }

    let footer_y = rect.y + geo.header + geo.field + geo.count as f32 * geo.row_h;
    gpu.rect(out, Rect { y: footer_y, h: line, ..rect }, theme::rgba(t.divider(), 1.0));
    let (hint, alert) = panel.footer();
    let color = if alert { theme::rgba(mix(t.fg, [255, 96, 80], 0.75), 1.0) } else { dim };
    gpu.ui_text(out, &hint, rect.x + pad, footer_y + (rect.y + rect.h - footer_y) / 2.0, rect.w - 2.0 * pad, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel() -> Panel {
        Panel::new(vec!["db prod".into(), "db staging".into(), "Router".into()])
    }

    #[test]
    fn filters_and_enters() {
        let mut p = panel();
        p.push("DB");
        assert_eq!(p.visible(), ["db prod", "db staging"]);
        p.step(1);
        assert_eq!(p.chosen(), Some("db staging"));
        assert_eq!(p.accept(false, true), Some(Request::Enter { name: "db staging".into(), newline: true }));
        p.push("x");
        assert_eq!(p.chosen(), None);
        assert_eq!(p.accept(false, true), None);
    }

    #[test]
    fn echoing_terminal_takes_two_returns() {
        let mut p = panel();
        assert_eq!(p.accept(true, true), None);
        assert!(p.warned && p.footer().1);
        // Anything else takes the warning back.
        p.step(1);
        assert!(!p.warned);
        assert_eq!(p.accept(true, false), None);
        assert_eq!(p.accept(true, false), Some(Request::Enter { name: "db staging".into(), newline: false }));
        // Escape dismisses a warning before it closes the panel.
        assert_eq!(p.accept(true, true), None);
        assert!(p.cancel());
        assert!(!p.cancel());
    }

    #[test]
    fn adds_changes_and_deletes() {
        let mut p = panel();
        p.add();
        assert_eq!(p.accept(false, true), None);
        assert_eq!(p.stage, Stage::Name, "an empty name goes nowhere");
        p.push("  new\x07 box ");
        assert_eq!(p.accept(false, true), None);
        assert_eq!((p.stage, p.name.as_str()), (Stage::Secret, "new box"));
        assert_eq!(p.accept(false, true), None, "an empty password is not saved");
        p.push("hunter2é");
        p.backspace();
        p.push("\n!");
        let Some(Request::Save { name, secret }) = p.accept(false, true) else { panic!() };
        assert_eq!((name.as_str(), secret.expose()), ("new box", "hunter2!"));
        assert_eq!(format!("{secret:?}"), "Secret(8 chars)");
        assert!(p.secret.is_empty() && p.stage == Stage::List);

        p.set_accounts(vec!["db prod".into(), "new box".into()], Some("new box"));
        assert_eq!(p.chosen(), Some("new box"));
        p.edit();
        assert!(p.stage == Stage::Secret && p.replaces());
        assert!(p.cancel());
        assert_eq!(p.stage, Stage::List);

        assert_eq!(p.delete(), None);
        assert!(p.deleting);
        assert_eq!(p.delete(), Some(Request::Delete("new box".into())));
        p.set_accounts(vec!["db prod".into()], None);
        assert_eq!(p.chosen(), Some("db prod"));
    }

    #[test]
    fn secrets_are_bounded_and_wiped() {
        let mut s = Secret::default();
        s.push(&"x".repeat(1000));
        assert_eq!(s.len(), MAX_SECRET);
        let (ptr, len) = (s.0.as_ptr(), s.0.len());
        s.clear();
        assert!(s.is_empty());
        // The buffer is still allocated (cleared, not freed): all zeroes.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        assert!(bytes.iter().all(|b| *b == 0));
    }
}
