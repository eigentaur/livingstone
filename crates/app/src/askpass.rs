//! `ssh`'s questions as dialogs. `ssh` has no terminal here, so it starts the program
//! in SSH_ASKPASS to ask (a key's passphrase, a password or code, whether a new
//! server is the right one). That program is Livingstone itself ([`helper`]), which
//! passes the question to the running app over a socket and prints the answer.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};

use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::*;

/// Started by `ssh`: ask the app, print what it says. Never returns.
pub fn helper(socket: &std::ffi::OsStr) -> ! {
    let question = std::env::args().nth(1).unwrap_or_default();
    let kind = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    let mut answer = Vec::new();
    let asked = UnixStream::connect(socket).and_then(|mut s| {
        write!(s, "{kind}\n{question}\0")?;
        s.read_to_end(&mut answer)
    });
    // "+answer", or nothing when it was cancelled.
    if asked.is_ok() && answer.first() == Some(&b'+') {
        let _ = std::io::stdout().write_all(&answer[1..]);
        println!();
        std::process::exit(0);
    }
    std::process::exit(1);
}

struct Asked {
    question: Question,
    answer: std::sync::mpsc::Sender<Option<String>>,
    /// Resolves when `ssh` is gone: connecting was cancelled, nobody waits.
    gone: oneshot::Receiver<()>,
}

/// Listen for questions, and have every tunnel ask here.
pub fn start(cx: &mut App) {
    let Ok(program) = std::env::current_exe() else { return };
    // $TMPDIR is this user's alone on macOS, and the folder is closed to others too.
    let dir = std::env::temp_dir().join(format!("livingstone-ask-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    if std::fs::create_dir(&dir).and_then(|()| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))).is_err() {
        return;
    }
    let path = dir.join("s");
    let Ok(listener) = UnixListener::bind(&path) else { return };
    db::set_askpass(program, path);
    let (tx, mut rx) = mpsc::unbounded::<Asked>();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || serve(stream, &tx));
        }
    });
    cx.on_app_quit(move |_| {
        let _ = std::fs::remove_dir_all(&dir);
        async {}
    })
    .detach();
    // One at a time: a second question waits for the first one's answer.
    cx.spawn(async move |cx| {
        while let Some(asked) = rx.next().await {
            let done = cx.update(|cx| ask(asked, cx));
            if let Some(done) = done {
                let _ = done.await;
            }
        }
    })
    .detach();
}

fn serve(mut stream: UnixStream, tx: &mpsc::UnboundedSender<Asked>) {
    let mut text = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read_exact(&mut byte).is_ok() && byte[0] != 0 && text.len() < 8192 {
        text.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&text).into_owned();
    let (kind, prompt) = text.split_once('\n').unwrap_or(("", &text));
    let (answer, answered) = std::sync::mpsc::channel();
    let (gone_tx, gone) = oneshot::channel();
    if tx.unbounded_send(Asked { question: Question::parse(kind, prompt), answer, gone }).is_err() {
        return;
    }
    if let Ok(mut watch) = stream.try_clone() {
        std::thread::spawn(move || {
            let _ = watch.read(&mut [0u8; 1]);
            let _ = gone_tx.send(());
        });
    }
    if let Ok(Some(text)) = answered.recv() {
        let _ = stream.write_all(format!("+{text}").as_bytes());
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Want {
    /// Something secret to type.
    Secret,
    /// "yes" or nothing.
    Trust,
    /// Only yes or no: the answer is the exit code.
    Confirm,
    /// Nothing: "touch your security key".
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
struct Question {
    want: Want,
    title: String,
    detail: String,
}

impl Question {
    /// `kind`: $SSH_ASKPASS_PROMPT. `prompt`: what ssh would print in a terminal.
    fn parse(kind: &str, prompt: &str) -> Self {
        let prompt = prompt.trim();
        let between = |a: &str, b: &str| Some(prompt.split_once(a)?.1.split_once(b)?.0.to_owned());
        if prompt.contains("(yes/no") {
            let host = between("authenticity of host '", "'").unwrap_or_else(|| "this server".into());
            // Its last line asks for "yes" in a terminal: the buttons do that.
            let detail = prompt.lines().filter(|l| !l.contains("(yes/no")).collect::<Vec<_>>().join("\n");
            return Self { want: Want::Trust, title: format!("Trust {}?", host.split(" (").next().unwrap_or(&host)), detail };
        }
        match kind {
            "confirm" => return Self { want: Want::Confirm, title: "ssh asks".into(), detail: prompt.into() },
            "none" => return Self { want: Want::Nothing, title: "ssh is waiting".into(), detail: prompt.into() },
            _ => {}
        }
        if let Some(key) = between("passphrase for key '", "'").or_else(|| between("passphrase for ", ":")) {
            let name = key.rsplit('/').next().unwrap_or(&key).to_owned();
            return Self { want: Want::Secret, title: format!("Passphrase for {name}"), detail: format!("The SSH key {key} is locked. If it is in your SSH agent, ssh won't ask.") };
        }
        if let Some(who) = prompt.strip_suffix("'s password:") {
            return Self { want: Want::Secret, title: format!("Password for {}", who.trim_start_matches('(').split(") ").last().unwrap_or(who)), detail: "Used once, not saved.".into() };
        }
        Self { want: Want::Secret, title: "ssh asks".into(), detail: prompt.into() }
    }
}

/// Show it in the window in front. The receiver resolves once it is off the screen;
/// `None`: there is no window to ask in, so the answer is no.
fn ask(asked: Asked, cx: &mut App) -> Option<oneshot::Receiver<()>> {
    let Asked { question, answer, gone } = asked;
    let handle = cx.active_window().or_else(|| cx.windows().first().copied())?;
    let (done_tx, done) = oneshot::channel::<()>();
    // Taken by whichever way out comes first; what is left then drops: "no".
    type Out = (std::sync::mpsc::Sender<Option<String>>, oneshot::Sender<()>, db::Question);
    let out: std::rc::Rc<std::cell::RefCell<Option<Out>>> = std::rc::Rc::new(std::cell::RefCell::new(Some((answer, done_tx, db::Question::new()))));
    let finish = {
        let out = out.clone();
        move |text: Option<String>| {
            if let Some((answer, _done, _question)) = out.borrow_mut().take() {
                let _ = answer.send(text);
            }
        }
    };
    let finish = std::rc::Rc::new(finish);
    handle
        .update(cx, |_, window, cx| {
            if !crate::ui::background() {
                window.activate_window();
            }
            let input = (question.want == Want::Secret).then(|| cx.new(|cx| InputState::new(window, cx).masked(true)));
            let (yes, no) = match question.want {
                Want::Secret => (Some("OK"), "Cancel"),
                Want::Trust => (Some("Trust"), "Cancel"),
                Want::Confirm => (Some("Allow"), "Cancel"),
                Want::Nothing => (None, "Cancel"),
            };
            let (shown, field, closed) = (question.clone(), input.clone(), finish.clone());
            window.open_alert_dialog(cx, move |alert, _, cx| {
                let (ok, entered, cancel, on_close) = (closed.clone(), closed.clone(), closed.clone(), closed.clone());
                let field_entered = field.clone();
                let (typed, want) = (field.clone(), shown.want);
                let secret = want == Want::Secret;
                let go = yes.map(|label| {
                    let b = crate::ui::dialog_button("ask-yes", label).on_click(move |_, window, cx| {
                        ok(Some(match (&typed, want) {
                            (Some(input), _) => input.read(cx).value().to_string(),
                            (None, Want::Trust) => "yes".into(),
                            _ => String::new(),
                        }));
                        window.close_dialog(cx);
                    });
                    if secret { b.primary() } else { b.outline() }
                });
                let stop = crate::ui::dialog_button("ask-no", no).on_click(move |_, window, cx| {
                    cancel(None);
                    window.close_dialog(cx);
                });
                let stop = if secret { stop.outline() } else { stop.primary() };
                // The safe one first, so it has the keyboard, except where one types.
                let buttons = crate::ui::dialog_buttons(cx);
                let buttons = if secret { buttons.children(go).child(stop) } else { buttons.child(stop).children(go) };
                crate::ui::dialog_style(alert, cx)
                    .title(shown.title.clone())
                    .description(
                        v_flex()
                            .gap_3()
                            .child(v_flex().children(shown.detail.lines().map(|l| div().child(l.to_owned()))))
                            .children(field.as_ref().map(Input::new)),
                    )
                    // Return: what was typed. Where nothing is, it is the safe answer.
                    .on_ok(move |_, _, cx| {
                        entered(field_entered.as_ref().map(|i| i.read(cx).value().to_string()));
                        true
                    })
                    .on_close(move |_, _, _| on_close(None))
                    .footer(buttons)
            });
            if let Some(input) = input {
                window.defer(cx, move |window, cx| input.update(cx, |s, cx| s.focus(window, cx)));
            }
        })
        .ok()?;
    // Nobody waits for the answer any more: take the question down.
    cx.spawn(async move |cx| {
        let _ = gone.await;
        if out.borrow().is_some() {
            finish(None);
            let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
        }
    })
    .detach();
    Some(done)
}

#[cfg(test)]
mod tests {
    use super::{Question, Want};

    #[test]
    fn questions_say_what_is_asked() {
        let q = Question::parse("", "Enter passphrase for key '/Users/me/.ssh/id_ed25519': ");
        assert_eq!((q.want, q.title.as_str()), (Want::Secret, "Passphrase for id_ed25519"));
        let q = Question::parse("", "me@bastion's password: ");
        assert_eq!((q.want, q.title.as_str()), (Want::Secret, "Password for me@bastion"));
        let q = Question::parse("", "(me@bastion) Verification code: ");
        assert_eq!((q.want, q.detail.as_str()), (Want::Secret, "(me@bastion) Verification code:"));
        let q = Question::parse("", "The authenticity of host 'db (10.0.0.1)' can't be established.\nED25519 key fingerprint is SHA256:abc.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ");
        assert_eq!((q.want, q.title.as_str()), (Want::Trust, "Trust db?"));
        assert!(q.detail.ends_with("SHA256:abc.") && !q.detail.contains("yes/no"));
        assert_eq!(Question::parse("confirm", "Allow use of key x?").want, Want::Confirm);
        assert_eq!(Question::parse("none", "Confirm user presence for key").want, Want::Nothing);
    }
}
