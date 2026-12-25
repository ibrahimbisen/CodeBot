mod common;
use codebot_browser::{
    input::Button,
    pane::PaneInput,
    tab::{Browser, BrowserEvent, DialogPolicy, Tab, WaitUntil},
    target::Target,
};
use common::*;
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::sync::broadcast::Receiver;

async fn page(tag: &str) -> Option<(Browser, Tab, PathBuf)> {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return None;
    }
    let (port, _) = serve().await;
    let (b, root) = launch(tag, DialogPolicy::Manual).await;
    let tab = b.open_tab("about:blank").await.unwrap();
    tab.navigate(&format!("http://127.0.0.1:{port}/30-popups.html"), WaitUntil::Load, Duration::from_secs(20)).await.unwrap();
    for _ in 0..100 {
        if tab.child_target_ids().len() == 1 && tab.page_contains("Drop", std::time::Instant::now() + Duration::from_secs(2)).await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(tab.child_target_ids().len(), 1, "the frame of the other origin has its own process");
    Some((b, tab, root))
}

async fn person(tab: &Tab, value: Value) {
    let input = PaneInput::parse(&value).unwrap();
    tab.expect_file_chooser(&input, None).await;
    tab.pane_input(&input).await.unwrap();
}

async fn press(tab: &Tab, x: f64, y: f64) {
    for action in ["move", "down", "up"] {
        person(tab, json!({"type": "pointer", "action": action, "x": x, "y": y, "button": "left", "clickCount": 1})).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
}

async fn key(tab: &Tab, name: &str) {
    let (code, text) = if name == " " { ("Space", " ") } else { (name, "") };
    for action in ["down", "char", "up"] {
        if action != "char" || !text.is_empty() {
            person(tab, json!({"type": "key", "action": action, "key": name, "code": code, "text": text})).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
}

async fn log(tab: &Tab) -> String {
    tokio::time::sleep(Duration::from_millis(250)).await;
    tab.eval("window.__log.splice(0).join(' ')").await.unwrap().as_str().unwrap().to_string()
}

async fn at(tab: &Tab, x: f64, y: f64) -> Value {
    tab.eval(&format!("document.elementFromPoint({x}, {y})?.tagName + ':' + document.elementFromPoint({x}, {y})?.textContent")).await.unwrap()
}

async fn chooser(events: &mut Receiver<BrowserEvent>) -> Option<(String, String, bool, String)> {
    let next = async {
        loop {
            if let BrowserEvent::FileChooser { session, input, multiple, folder: false, accept, .. } = events.recv().await.unwrap() {
                return (session, input, multiple, accept);
            }
        }
    };
    tokio::time::timeout(Duration::from_millis(1_500), next).await.ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_of_a_select_opens_in_the_picture() {
    let Some((b, tab, root)) = page("lists").await else { return };

    press(&tab, 60.0, 25.0).await;
    assert_eq!(at(&tab, 60.0, 80.0).await, json!("OPTION:Blue"), "the list is part of the page");
    press(&tab, 60.0, 80.0).await;
    assert_eq!(log(&tab).await, "list:input:b:true list:change:b:true");
    let left = "document.querySelectorAll('[data-list-shown]').length + document.adoptedStyleSheets.length";
    assert_eq!(tab.eval(left).await.unwrap(), json!(0), "the page is as before when the list is closed");

    key(&tab, " ").await;
    assert_eq!(tab.eval("document.getElementById('list').matches(':open')").await.unwrap(), json!(true));
    key(&tab, "ArrowDown").await;
    key(&tab, "Enter").await;
    assert_eq!(log(&tab).await, "list:input:y:true list:change:y:true", "a key chooses, and does not send the form");

    press(&tab, 60.0, 25.0).await;
    press(&tab, 900.0, 200.0).await;
    assert_eq!(tab.eval("document.getElementById('list').matches(':open')").await.unwrap(), json!(false));
    assert_eq!(log(&tab).await, "");

    press(&tab, 60.0, 275.0).await;
    press(&tab, 60.0, 330.0).await;
    assert_eq!(log(&tab).await, "child:list:2", "a frame of another process");

    b.close().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_gets_the_files_that_the_person_chooses() {
    let Some((b, tab, root)) = page("files").await else { return };
    let mut events = b.events();
    let (one, two) = (root.join("one.txt"), root.join("two words.txt"));
    std::fs::write(&one, "first").unwrap();
    std::fs::write(&two, "second").unwrap();
    let paths = [one.to_string_lossy().into_owned(), two.to_string_lossy().into_owned()];

    tab.click_at(400.0, 25.0, Button::Left, 1, 0).await.unwrap();
    assert!(chooser(&mut events).await.is_none(), "the click of an agent asks nobody");
    assert_eq!(log(&tab).await, "made:cancel");

    press(&tab, 400.0, 25.0).await;
    let (session, input, multiple, accept) = chooser(&mut events).await.expect("a button that opens the file window by script");
    assert_eq!((multiple, accept.as_str()), (true, ".txt"));
    tab.choose_files(&session, &input, &paths).await.unwrap();
    assert_eq!(log(&tab).await, "made:one.txt:5,two words.txt:6");

    press(&tab, 400.0, 25.0).await;
    let (session, input, ..) = chooser(&mut events).await.unwrap();
    tab.choose_files(&session, &input, &[]).await.unwrap();
    assert_eq!(log(&tab).await, "made:cancel");

    press(&tab, 560.0, 25.0).await;
    let (session, input, multiple, _) = chooser(&mut events).await.expect("a label");
    assert!(!multiple);
    tab.choose_files(&session, &input, &paths[..1]).await.unwrap();
    assert_eq!(log(&tab).await, "one:one.txt:5");

    tab.upload_target(&Target::Css { selector: "#made".into(), nth: None }, &paths[1..]).await.unwrap();
    assert_eq!(log(&tab).await, "made:two words.txt:6");
    assert!(chooser(&mut events).await.is_none(), "an upload of an agent asks nobody");

    press(&tab, 200.0, 275.0).await;
    let (session, input, ..) = chooser(&mut events).await.expect("a frame of another process");
    tab.choose_files(&session, &input, &paths[1..]).await.unwrap();
    assert_eq!(log(&tab).await, "child:file:two words.txt");

    press(&tab, 400.0, 25.0).await;
    assert!(chooser(&mut events).await.is_some(), "the person can choose again after the upload of an agent");

    b.close().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_files_reach_a_place_without_a_file_field() {
    let Some((b, tab, root)) = page("drops").await else { return };
    let file = root.join("one.txt");
    std::fs::write(&file, "first").unwrap();
    let paths = [file.to_string_lossy().into_owned()];

    tab.drop_files(750.0, 25.0, &paths).await.unwrap();
    assert_eq!(log(&tab).await, "zone:one.txt:5");
    tab.drop_files(400.0, 275.0, &paths).await.unwrap();
    assert_eq!(log(&tab).await, "child:zone:one.txt");
    tab.drop_files(900.0, 200.0, &paths).await.unwrap();
    assert_eq!(tab.eval("location.pathname").await.unwrap(), json!("/30-popups.html"), "a drop beside it leaves the page open");

    b.close().await;
    let _ = std::fs::remove_dir_all(root);
}

async fn menu(tab: &Tab, x: f64, y: f64) -> Value {
    let mut menu = Value::Null;
    for action in ["move", "down", "up"] {
        let input = PaneInput::parse(&json!({"type": "pointer", "action": action, "x": x, "y": y, "button": "right", "clickCount": 1})).unwrap();
        tab.watch_context_menu(&input).await;
        tab.pane_input(&input).await.unwrap();
        let found = tab.context_menu(&input).await;
        if !found.is_null() {
            menu = found;
        }
    }
    menu
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_right_click_gives_the_menu_of_the_place() {
    let Some((b, tab, root)) = page("menu").await else { return };

    let found = menu(&tab, 875.0, 25.0).await;
    assert!(found["link"].as_str().unwrap().ends_with("/next.html"), "{found}");
    assert!(found["image"].as_str().unwrap().starts_with("data:image/gif"), "{found}");
    assert_eq!(found["editable"], json!(false));

    let found = menu(&tab, 30.0, 215.0).await;
    assert_eq!((&found["editable"], &found["link"], &found["image"]), (&json!(true), &json!(""), &json!("")));

    assert_eq!(menu(&tab, 200.0, 215.0).await, Value::Null, "a page can have its own menu");
    let found = menu(&tab, 550.0, 275.0).await;
    assert!(found["link"].as_str().unwrap().ends_with("/child-next.html"), "{found}");

    press(&tab, 60.0, 25.0).await;
    press(&tab, 60.0, 80.0).await;
    assert_eq!(log(&tab).await, "list:input:b:true list:change:b:true", "the page works as before after the menu");

    b.close().await;
    let _ = std::fs::remove_dir_all(root);
}
