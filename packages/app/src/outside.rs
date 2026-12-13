// Copied from bdag (packages/app/src/outside.rs); keep in sync until the shared shell is extracted.
//! Everything the app does outside itself: open a browser, copy to the
//! clipboard, raise a desktop notification.
//!
//! Test builds never touch the machine: each effect is recorded in
//! [`recorded`] instead, so tests can check it and random input can't open
//! pages or overwrite the clipboard.

#[cfg(test)]
thread_local! {
    static RECORDED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What test code would have done outside (`open <url>`, `copy <text>`,
/// `notify <text>`), oldest first; reading clears it.
#[cfg(test)]
#[must_use]
pub fn recorded() -> Vec<String> {
    RECORDED.with(|r| std::mem::take(&mut *r.borrow_mut()))
}

#[cfg(test)]
fn record(what: String) {
    RECORDED.with(|r| r.borrow_mut().push(what));
}

/// Open `url` in the user's browser.
///
/// # Errors
///
/// Why the browser could not be started.
#[cfg_attr(test, allow(clippy::unnecessary_wraps))] // tests record instead of failing
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(test)]
    {
        record(format!("open {url}"));
        Ok(())
    }
    #[cfg(not(test))]
    {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        std::process::Command::new(opener)
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Put `text` on the system clipboard.
///
/// # Errors
///
/// Why the clipboard could not be written.
#[cfg_attr(test, allow(clippy::unnecessary_wraps))] // tests record instead of failing
pub fn copy(text: &str) -> Result<(), String> {
    #[cfg(test)]
    {
        record(format!("copy {text}"));
        Ok(())
    }
    #[cfg(not(test))]
    {
        bmux_clipboard::copy_text(text).map_err(|e| e.to_string())
    }
}

/// A desktop notification through the terminal (OSC 9), in one write.
pub fn notify(text: &str) {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    #[cfg(test)]
    record(format!("notify {clean}"));
    #[cfg(not(test))]
    {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(format!("\x1b]9;{clean}\x07").as_bytes());
        let _ = out.flush();
    }
}
