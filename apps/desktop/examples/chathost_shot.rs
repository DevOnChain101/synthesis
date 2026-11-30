//! Development only: the Super Agent session chat on a sample conversation, offscreen (see
//! `superagent::chathost::shot`). `cargo run -p synthesis-desktop --features shot --example chathost_shot -- DIR`.

#[cfg(feature = "shot")]
fn main() {
    use synthesis_desktop::superagent::chathost::shot::{Scene, render};
    let dir = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    for (name, scene) in [
        ("chathost", Scene::Permission),
        ("chathost-edit", Scene::Edit),
        ("chathost-question", Scene::Question),
        ("chathost-plan", Scene::Plan),
        ("chathost-idle", Scene::Idle),
        ("chathost-markdown", Scene::Markdown),
    ] {
        let p = std::path::Path::new(&dir).join(format!("{name}.png"));
        if let Err(e) = render(&p, scene, (900., 1000.)) {
            eprintln!("chathost_shot: {name}: {e}");
        }
    }
}

#[cfg(not(feature = "shot"))]
fn main() {}
