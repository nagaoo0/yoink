//! the Settings window: local AI connection, tagging rules and vocabulary

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rune::{Key, Runtime, TextEdit};
use yoink::tagging::{Provider, Tagging};

use crate::state::State;
use crate::tag_settings::Probe;
use crate::tests::{click, press, runtime, settle, type_text, wait};

fn data_dir(test: &str) -> (PathBuf, PathBuf) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/ui-test-{test}"))
        .join(std::process::id().to_string());
    let _ = fs::remove_dir_all(&base);
    let data = base.join("data");
    fs::create_dir_all(&data).unwrap();
    (base, data)
}

fn shown(rt: &Runtime<State>, role: &str, name: &str) -> bool {
    !rt.find_all_by_role(role, name).is_empty()
}

/// an Ollama that answers `/api/tags` with the given body, `times` times
fn fake_ollama(body: &'static str, times: usize) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for _ in 0..times {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let n = stream.read(&mut request).unwrap_or(0);
            let text = String::from_utf8_lossy(&request[..n]);
            assert!(text.starts_with("GET /api/tags HTTP/1.1"), "{text}");
            let chunked = body.len() > 40;
            let reply = if chunked {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                    body.len(),
                    body
                );
                head
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    (port, handle)
}

fn open_with(test: &str) -> (Runtime<State>, PathBuf, PathBuf) {
    let (base, data) = data_dir(test);
    let mut state = State::default();
    state.open(data.clone(), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "load", |s| s.loaded);
    click(&mut rt, "Settings");
    (rt, base, data)
}

#[test]
fn the_settings_window_edits_and_saves_tagging_settings() {
    let (mut rt, base, data) = open_with("settings-save");
    assert!(shown(&rt, "dialog", "Settings"));
    assert!(!data.join("tagging.json").exists());
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert_eq!(draft.model.text, "qwen3:8b");
    assert_eq!(draft.host.text, "http://127.0.0.1:11434");
    assert_eq!(draft.max_tags, 5);
    assert_eq!(draft.vision.text, "");
    assert!(draft.vocab.text.contains("wood = wooden"));
    assert!(draft.auto_rules.text.contains("folder: kitbash"));

    // typing into a field changes the draft, not the file
    rt.click_by_role("textbox", "Model");
    settle(&mut rt);
    press(&mut rt, Key::Command('a'));
    type_text(&mut rt, "llama3.1:8b");
    assert_eq!(
        rt.state.tag_settings.as_ref().unwrap().model.text,
        "llama3.1:8b"
    );

    // other edits, as the sliders and boxes would make them
    rt.update(|s, _| {
        let d = s.tag_settings.as_mut().unwrap();
        d.host = TextEdit::new(" http://127.0.0.1:9999/ ");
        d.vision = TextEdit::new(" gemma3:4b ");
        d.vocab = TextEdit::new("# mine\nWood = Wooden,  Timber\nstone\n");
        d.rules = TextEdit::new("Tag carefully. At most {max_tags}.");
        d.auto_rules = TextEdit::new("folder: crates => crate, prop\n");
        d.max_tags = 3;
        d.include_tagged = true;
    });
    settle(&mut rt);
    // the checkbox sits below the fold of the scrolling body
    rt.update(|_, tx| tx.scroll_into_view("set-include-tagged"));
    settle(&mut rt);
    rt.click("set-include-tagged");
    settle(&mut rt);
    assert!(!rt.state.tag_settings.as_ref().unwrap().include_tagged);
    rt.click("set-include-tagged");
    settle(&mut rt);
    assert!(rt.state.tag_settings.as_ref().unwrap().include_tagged);
    assert!(!data.join("tagging.json").exists());

    click(&mut rt, "Save");
    assert!(rt.state.tag_settings.is_none());
    let saved = Tagging::load(&data);
    assert_eq!(saved.ai.host, "http://127.0.0.1:9999");
    assert_eq!(saved.ai.model, "llama3.1:8b");
    assert_eq!(saved.ai.vision_model, "gemma3:4b");
    assert_eq!(saved.tags.vocab, "# mine\nwood = wooden, timber\nstone\n");
    assert_eq!(saved.tags.rules, "Tag carefully. At most {max_tags}.");
    assert_eq!(saved.tags.auto_rules, "folder: crates => crate, prop\n");
    assert_eq!(saved.tags.max_tags, 3);
    assert!(saved.tags.include_tagged);
    // what the window does not show is still there
    assert_eq!(saved.ai.timeout, 300);
    assert!(!saved.ai.think);

    // the saved values come back, and Cancel throws changes away
    click(&mut rt, "Settings");
    assert_eq!(
        rt.state.tag_settings.as_ref().unwrap().model.text,
        "llama3.1:8b"
    );
    assert_eq!(
        rt.state.tag_settings.as_ref().unwrap().vision.text,
        "gemma3:4b"
    );
    assert!(
        rt.state
            .tag_settings
            .as_ref()
            .unwrap()
            .auto_rules
            .text
            .contains("=> crate, prop")
    );
    rt.update(|s, _| s.set_max_tags(9));
    settle(&mut rt);
    click(&mut rt, "Cancel");
    assert!(rt.state.tag_settings.is_none());
    assert_eq!(Tagging::load(&data).tags.max_tags, 3);

    // Escape closes it too
    click(&mut rt, "Settings");
    press(&mut rt, Key::Escape);
    assert!(rt.state.tag_settings.is_none());

    drop(rt);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn a_mistake_in_the_settings_keeps_the_window_open_and_nothing_is_saved() {
    let (mut rt, base, data) = open_with("settings-check");

    for (field, value, wanted) in [
        ("vocab", "wood\nlow poly\n", "low-poly"),
        ("vocab", "wood\nWood\n", "listed twice"),
        ("vocab", "# nothing here\n", "at least one tag"),
        ("model", "   ", "model"),
        ("vision", "qwen 2.5 vl", "vision model"),
        ("host", "127.0.0.1:11434", "http://"),
        ("rules", "  \n", "rules"),
    ] {
        rt.update(|s, _| {
            let d = s.tag_settings.as_mut().unwrap();
            // everything else is fine, only one field is wrong
            d.host = TextEdit::new("http://127.0.0.1:11434");
            d.model = TextEdit::new("qwen3:8b");
            d.vision = TextEdit::new("");
            d.rules = TextEdit::new("Rules {max_tags}");
            d.vocab = TextEdit::new("wood\n");
            match field {
                "vocab" => d.vocab = TextEdit::new(value),
                "model" => d.model = TextEdit::new(value),
                "vision" => d.vision = TextEdit::new(value),
                "host" => d.host = TextEdit::new(value),
                _ => d.rules = TextEdit::new(value),
            }
        });
        settle(&mut rt);
        click(&mut rt, "Save");
        let draft = rt.state.tag_settings.as_ref().expect("window stays open");
        let error = draft.error.clone().unwrap_or_default();
        assert!(error.contains(wanted), "{field} = {value:?}: {error}");
        assert!(!data.join("tagging.json").exists());
    }

    // a vocabulary mistake is pointed out under the box before Save is even pressed
    rt.update(|s, _| s.clear_settings_error());
    rt.update(|s, _| {
        s.tag_settings.as_mut().unwrap().vocab = TextEdit::new("wood\nlow poly\n");
    });
    settle(&mut rt);
    assert!(rt.find("settings-body").is_some());

    // fixing it lets the save through
    rt.update(|s, _| {
        let d = s.tag_settings.as_mut().unwrap();
        d.host = TextEdit::new("http://127.0.0.1:11434");
        d.model = TextEdit::new("qwen3:8b");
        d.rules = TextEdit::new("Rules {max_tags}");
        d.vocab = TextEdit::new("wood\nlow-poly\n");
    });
    settle(&mut rt);
    click(&mut rt, "Save");
    assert!(rt.state.tag_settings.is_none());
    assert_eq!(Tagging::load(&data).tags.vocab, "wood\nlow-poly\n");

    drop(rt);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn previews_under_the_pointer_can_be_turned_off() {
    let (mut rt, base, data) = open_with("settings-hover");
    assert!(rt.state.tag_settings.as_ref().unwrap().hover);
    rt.update(|_, tx| tx.scroll_into_view("set-hover"));
    settle(&mut rt);
    rt.click_by_role("checkbox", "Preview files under the pointer");
    settle(&mut rt);
    click(&mut rt, "Save");
    assert!(rt.state.settings.hover_off);
    assert!(crate::settings::Settings::load(&data).hover_off);
    click(&mut rt, "Settings");
    assert!(!rt.state.tag_settings.as_ref().unwrap().hover);

    drop(rt);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn the_connection_test_lists_the_models_ollama_has() {
    // long enough to be sent chunked, as Go's http server may do
    let (port, server) = fake_ollama(
        r#"{"models":[{"name":"qwen3:8b","size":5225385984},{"name":"llama3.1:latest","size":4900000000},{"name":"gemma3:4b","size":3300000000}]}"#,
        2,
    );
    let (mut rt, base, data) = open_with("settings-probe");
    assert!(rt.find("ai-status").is_none());
    rt.update(|s, _| {
        s.tag_settings.as_mut().unwrap().host = TextEdit::new(format!("http://127.0.0.1:{port}"));
    });
    settle(&mut rt);
    click(&mut rt, "Test connection");
    wait(&mut rt, "the connection test", |s| {
        matches!(
            s.tag_settings.as_ref().and_then(|d| d.probe.as_ref()),
            Some(Probe::Done(_))
        )
    });
    settle(&mut rt);
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert!(matches!(draft.probe, Some(Probe::Done(Ok(_)))));
    assert_eq!(draft.models, ["gemma3:4b", "llama3.1:latest", "qwen3:8b"]);
    assert!(rt.find("ai-status").is_some());
    assert!(rt.find("ai-models").is_some());

    // clicking an installed model puts it in the model field
    rt.update(|_, tx| tx.scroll_into_view("ai-models"));
    settle(&mut rt);
    rt.click_by_role("button", "llama3.1:latest");
    settle(&mut rt);
    assert_eq!(
        rt.state.tag_settings.as_ref().unwrap().model.text,
        "llama3.1:latest"
    );
    // and for the vision model each chip has its own button
    assert!(shown(&rt, "button", "Use gemma3:4b as vision model"));
    rt.update(|_, tx| tx.scroll_into_view("ai-vision-models"));
    settle(&mut rt);
    rt.click_by_role("button", "Use gemma3:4b as vision model");
    settle(&mut rt);
    assert_eq!(
        rt.state.tag_settings.as_ref().unwrap().vision.text,
        "gemma3:4b"
    );

    // checking again says that this one is installed
    click(&mut rt, "Test connection");
    wait(&mut rt, "the second connection test", |s| {
        matches!(
            s.tag_settings.as_ref().and_then(|d| d.probe.as_ref()),
            Some(Probe::Done(Ok(_)))
        )
    });
    server.join().unwrap();

    // and an address where nothing listens is reported, not hidden
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    rt.update(|s, _| {
        s.tag_settings.as_mut().unwrap().host =
            TextEdit::new(format!("http://127.0.0.1:{closed_port}"));
        s.ai_address_changed();
    });
    settle(&mut rt);
    assert!(rt.state.tag_settings.as_ref().unwrap().probe.is_none());
    click(&mut rt, "Test connection");
    wait(&mut rt, "the failed connection test", |s| {
        matches!(
            s.tag_settings.as_ref().and_then(|d| d.probe.as_ref()),
            Some(Probe::Done(Err(_)))
        )
    });
    settle(&mut rt);
    let draft = rt.state.tag_settings.as_ref().unwrap();
    let Some(Probe::Done(Err(error))) = &draft.probe else {
        panic!("expected an error");
    };
    assert!(
        error.contains("connect") || error.contains("Ollama"),
        "{error}"
    );
    assert!(draft.models.is_empty());
    assert!(rt.find("ai-status").is_some());

    // saving still works with the checked address and model
    click(&mut rt, "Save");
    let saved = Tagging::load(&data);
    assert_eq!(saved.ai.model, "llama3.1:latest");
    assert_eq!(saved.ai.vision_model, "gemma3:4b");
    assert_eq!(saved.ai.host, format!("http://127.0.0.1:{closed_port}"));

    drop(rt);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn the_connection_test_is_quick_on_a_wrong_address() {
    // a host that resolves to nothing local is refused by the parser, not waited on
    let started = std::time::Instant::now();
    let error = yoink::tagging::installed_models(
        Provider::Ollama,
        "ftp://127.0.0.1:11434",
        Duration::from_secs(5),
    )
    .unwrap_err();
    assert!(
        error.contains("http://") && error.contains("Ollama"),
        "{error}"
    );
    let error = yoink::tagging::installed_models(
        Provider::LmStudio,
        "http://127.0.0.1:notaport",
        Duration::from_secs(5),
    )
    .unwrap_err();
    assert!(error.contains("port"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// an LM Studio local server answering `/v1/models` with the given body, `times` times
fn fake_lmstudio(body: &'static str, times: usize) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for _ in 0..times {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let n = stream.read(&mut request).unwrap_or(0);
            let text = String::from_utf8_lossy(&request[..n]);
            assert!(text.starts_with("GET /v1/models HTTP/1.1"), "{text}");
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    (port, handle)
}

#[test]
fn lm_studio_is_a_choice_with_its_own_address_and_models() {
    let (port, server) = fake_lmstudio(
        r#"{"object":"list","data":[{"id":"qwen/qwen3-8b","object":"model"},{"id":"google/gemma-3-4b","object":"model"}]}"#,
        1,
    );
    let (mut rt, base, data) = open_with("settings-lmstudio");

    // switching swaps the address while it is still the other server's default
    rt.click_by_role("radio", "LM Studio");
    settle(&mut rt);
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert_eq!(draft.provider, Provider::LmStudio);
    assert_eq!(draft.host.text, "http://127.0.0.1:1234");
    assert_eq!(draft.model.text, "qwen3:8b");
    rt.click_by_role("radio", "Ollama");
    settle(&mut rt);
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert_eq!(draft.provider, Provider::Ollama);
    assert_eq!(draft.host.text, "http://127.0.0.1:11434");

    // an address with /v1 on the end, as LM Studio shows it
    rt.click_by_role("radio", "LM Studio");
    settle(&mut rt);
    rt.update(|s, _| {
        let d = s.tag_settings.as_mut().unwrap();
        d.host = TextEdit::new(format!("http://127.0.0.1:{port}/v1/"));
        s.ai_address_changed();
    });
    settle(&mut rt);
    click(&mut rt, "Test connection");
    wait(&mut rt, "the LM Studio check", |s| {
        matches!(
            s.tag_settings.as_ref().and_then(|d| d.probe.as_ref()),
            Some(Probe::Done(_))
        )
    });
    settle(&mut rt);
    server.join().unwrap();
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert!(
        matches!(draft.probe, Some(Probe::Done(Ok(_)))),
        "{:?}",
        draft.probe
    );
    assert_eq!(draft.models, ["google/gemma-3-4b", "qwen/qwen3-8b"]);
    assert!(rt.find("ai-status").is_some());

    // the chips fill both model fields with LM Studio's ids
    rt.update(|_, tx| tx.scroll_into_view("ai-models"));
    settle(&mut rt);
    rt.click_by_role("button", "qwen/qwen3-8b");
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_into_view("ai-vision-models"));
    settle(&mut rt);
    rt.click_by_role("button", "Use google/gemma-3-4b as vision model");
    settle(&mut rt);
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert_eq!(draft.model.text, "qwen/qwen3-8b");
    assert_eq!(draft.vision.text, "google/gemma-3-4b");

    click(&mut rt, "Save");
    let saved = Tagging::load(&data);
    assert_eq!(saved.ai.provider, Provider::LmStudio);
    assert_eq!(saved.ai.host, format!("http://127.0.0.1:{port}"));
    assert_eq!(saved.ai.model, "qwen/qwen3-8b");
    assert_eq!(saved.ai.vision_model, "google/gemma-3-4b");
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join("tagging.json")).unwrap()).unwrap();
    assert_eq!(json["ai"]["provider"], "lmstudio");

    // the choice is remembered, and a chosen address is kept when trying the other server
    click(&mut rt, "Settings");
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert_eq!(draft.provider, Provider::LmStudio);
    assert_eq!(draft.host.text, format!("http://127.0.0.1:{port}"));
    rt.click_by_role("radio", "Ollama");
    settle(&mut rt);
    let draft = rt.state.tag_settings.as_ref().unwrap();
    assert_eq!(draft.provider, Provider::Ollama);
    assert_eq!(draft.host.text, format!("http://127.0.0.1:{port}"));
    click(&mut rt, "Cancel");
    assert_eq!(Tagging::load(&data).ai.provider, Provider::LmStudio);

    drop(rt);
    let _ = fs::remove_dir_all(base);
}
