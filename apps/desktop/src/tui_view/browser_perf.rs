//! Measurement of the Browser tab's pipeline against a real local browser (not a pass/fail test):
//! `cargo test -p synthesis-desktop --features shot [--release] browser_perf -- --ignored --nocapture`

use std::io::{Read as _, Write as _};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use synthesis_browser::{
    BrowserOptions, BrowserRuntime, PageInput, PageView, UrlPolicy, ViewMetrics, WaitUntil,
};

use super::{Act, BrowserPane, Feed, PageState, Source, decode};

/// Text rows and gradients (what a real page costs to encode); `/anim` also moves a box every frame.
fn page(anim: bool) -> String {
    let rows: String = (0..1500)
        .map(|i| {
            format!(
                "<p style='margin:0;padding:3px;background:hsl({},50%,{}%)'>Row {i}: the quick brown fox jumps over the lazy dog 0123456789</p>",
                i * 7 % 360,
                75 + i % 20
            )
        })
        .collect();
    let js = if anim {
        "<div id=b style='position:fixed;top:20px;width:120px;height:120px;background:#c33'></div><script>let n=0;(function f(){n++;b.style.left=(n*7%600)+'px';requestAnimationFrame(f)})()</script>"
    } else {
        ""
    };
    format!("<!doctype html><body style='margin:0;font:14px sans-serif'>{rows}{js}</body>")
}

fn serve() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = l.local_addr().expect("addr");
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let body = page(String::from_utf8_lossy(&buf[..n]).starts_with("GET /anim"));
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://{addr}")
}

struct Real(PageView);
/// When the stream first handed over each scroll position.
static SCROLLS: std::sync::Mutex<Vec<(Instant, f64)>> = std::sync::Mutex::new(Vec::new());

struct Stream(synthesis_browser::FrameStream);
impl Feed for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<synthesis_browser::Frame>> {
        Box::pin(async {
            let f = self.0.next().await;
            if let (Some(f), Ok(mut s)) = (&f, SCROLLS.lock())
                && s.last().is_none_or(|l| l.1 != f.meta.scroll_y)
            {
                s.push((Instant::now(), f.meta.scroll_y));
            }
            f
        })
    }
}
impl Source for Real {
    fn ready(&self) -> bool {
        true
    }
    fn check(&self, raw: &str) -> Result<String, String> {
        Ok(raw.into())
    }
    fn view(&self, on: bool, fit: Option<ViewMetrics>) -> BoxFuture<'static, Result<(), String>> {
        let pv = self.0.clone();
        Box::pin(async move {
            match fit {
                Some(m) if on => pv.view_fit(true, m).await,
                _ => pv.view(on, 1600, 1000).await,
            }
            .map_err(|e| e.to_string())
        })
    }
    fn frames(&self) -> Option<Box<dyn Feed>> {
        Some(Box::new(Stream(self.0.frames())))
    }
    fn page(&self) -> BoxFuture<'static, Result<PageState, String>> {
        Box::pin(async { Ok(PageState::default()) })
    }
    fn act(&self, _: Act) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn input(&self, ev: PageInput) -> BoxFuture<'static, Result<(), String>> {
        let pv = self.0.clone();
        Box::pin(async move { pv.input(ev).await.map_err(|e| e.to_string()) })
    }
}

fn stats(name: &str, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    if v.is_empty() {
        return println!("{name:<34} no samples");
    }
    let q = |p: f64| v[((v.len() as f64 * p) as usize).min(v.len() - 1)];
    println!(
        "{name:<34} n {:>4}  avg {:>7.1}  p50 {:>7.1}  p95 {:>7.1}  max {:>7.1}",
        v.len(),
        v.iter().sum::<f64>() / v.len() as f64,
        q(0.5),
        q(0.95),
        q(1.0)
    );
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

/// The identity of the frame the pane holds now.
fn shown(bp: &BrowserPane) -> usize {
    bp.snapshot()
        .0
        .map_or(0, |d| Arc::as_ptr(&d.image) as usize)
}

/// Watches the pane for `dur`: the times (ms) at which the held frame changed.
fn watch(bp: &BrowserPane, from: Instant, dur: Duration) -> Vec<f64> {
    let (mut last, mut at) = (shown(bp), vec![]);
    let end = Instant::now() + dur;
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
        let now = shown(bp);
        if now != last {
            last = now;
            at.push(ms(from));
        }
    }
    at
}

/// The UI thread's share of a frame: one `draw` that paints an image, new each time (atlas upload and free) or
/// the same one. The rest of the window is not in it (`--shot ... --perf N` measures the view).
#[cfg(feature = "shot")]
fn paint(jpegs: &[Vec<u8>]) {
    use gpui::{AppContext as _, Context, Corners, Window, canvas, prelude::*, px, size};

    struct One(Option<super::Decoded>);
    impl gpui::Render for One {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let d = self.0.clone();
            canvas(
                |_, _, _| {},
                move |b, (), window, _| {
                    if let Some(d) = &d {
                        let _ =
                            window.paint_image(b, b, Corners::default(), d.image.clone(), 0, false);
                    }
                },
            )
            .size_full()
        }
    }
    let mut cx = gpui::HeadlessAppContext::with_platform(
        // a test thread is not the main thread: no platform text system (nothing here draws text)
        Arc::new(gpui::NoopTextSystem),
        Arc::new(crate::brand::Assets),
        gpui_platform::current_headless_renderer,
    );
    let mut view = None;
    let win = cx
        .open_window(size(px(1400.), px(900.)), |_, cx| {
            let v = cx.new(|_| One(None));
            view = Some(v.clone());
            v
        })
        .expect("window");
    let view = view.expect("view");
    for fresh in [false, true] {
        let mut took = vec![];
        let mut now: Option<super::Decoded> = None;
        for j in jpegs.iter().take(40) {
            if fresh || now.is_none() {
                let next = decode(j).expect("decode");
                let old = now.replace(next);
                view.update(&mut cx, |v, _| v.0 = now.clone());
                if let Some(old) = old {
                    cx.update_window(win.into(), |_, window, _| window.drop_image(old.image))
                        .expect("window")
                        .expect("drop");
                }
            }
            let t = Instant::now();
            cx.update_window(win.into(), |_, window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            })
            .expect("window");
            took.push(ms(t));
        }
        stats(
            if fresh {
                "paint, new frame ms"
            } else {
                "paint, same frame ms"
            },
            took,
        );
    }
}

#[test]
#[ignore = "a measurement against a real browser"]
fn browser_perf() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let env = synthesis_config::Env::from_process();
    let dir = tempfile::tempdir().expect("dir");
    let mut o = BrowserOptions::new(dir.path());
    o.policy = UrlPolicy {
        allow_private_network: true,
        ..Default::default()
    };
    let base = serve();
    let br = Arc::new(
        rt.block_on(BrowserRuntime::launch(o, &env))
            .expect("browser"),
    );
    let pv = PageView::new(br.clone());
    let go = |path: &str| {
        rt.block_on(br.navigate(&format!("{base}{path}"), WaitUntil::Load))
            .expect("navigate");
    };
    for (w, h) in [(900.0, 700.0), (1400.0, 900.0)] {
        let m = ViewMetrics::fit(w, h, 2.0).expect("metrics");
        println!("\n== pane {w}x{h} at 2x: frame {:?}", m.pixels());

        // 1. the raw stream and the cost of a decode
        go("/anim");
        rt.block_on(pv.view_fit(true, m)).expect("view");
        let frames = pv.frames();
        let (mut jpegs, t) = (vec![], Instant::now());
        while t.elapsed() < Duration::from_secs(5) {
            match rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), frames.next()).await
            }) {
                Ok(Some(f)) => jpegs.push(f.jpeg),
                _ => break,
            }
        }
        let kb = jpegs.iter().map(Vec::len).sum::<usize>() / jpegs.len().max(1) / 1024;
        println!(
            "stream (no decode): {:.1} fps, {kb} KB per frame",
            jpegs.len() as f64 / t.elapsed().as_secs_f64()
        );
        let mut dec = vec![];
        for j in jpegs.iter().take(40) {
            let t = Instant::now();
            std::hint::black_box(decode(j).expect("decode"));
            dec.push(ms(t));
        }
        stats("decode to BGRA ms", dec);
        rt.block_on(pv.view(false, 1, 1)).expect("off");

        // 2. the pane's own pipeline
        let mut bp = BrowserPane::default();
        bp.attach(Arc::new(Real(pv.clone())), rt.handle().clone());
        bp.fit.send_replace(Some(m));
        bp.sync(true);
        std::thread::sleep(Duration::from_secs(2));
        let at = watch(&bp, Instant::now(), Duration::from_secs(5));
        println!("pane, animated page: {:.1} fps", at.len() as f64 / 5.0);
        stats(
            "pane, frame interval ms",
            at.windows(2).map(|w| w[1] - w[0]).collect(),
        );

        // 3. one wheel turn on a still page to the next frame
        go("/long");
        std::thread::sleep(Duration::from_secs(1));
        let mut lat = vec![];
        for i in 0..40 {
            std::thread::sleep(Duration::from_millis(250 + (i * 7) % 33));
            let was = shown(&bp);
            let t = Instant::now();
            bp.input(PageInput::Wheel {
                x: 300.,
                y: 300.,
                dx: 0.,
                dy: 120.,
                mods: 0,
            });
            while shown(&bp) == was && ms(t) < 1000. {
                std::thread::sleep(Duration::from_micros(500));
            }
            lat.push(ms(t));
        }
        stats("wheel -> new frame ms", lat);

        // 4. a trackpad scroll: 120 wheel events a second for 2 s, with a pointer move between every other one
        for mixed in [false, true] {
            std::thread::sleep(Duration::from_secs(1));
            let t = Instant::now();
            let (mut seen, mut last) = (vec![], shown(&bp));
            let mut tick = |bp: &BrowserPane, seen: &mut Vec<f64>| {
                let n = shown(bp);
                if n != last {
                    last = n;
                    seen.push(ms(t));
                }
            };
            for i in 0..240u32 {
                bp.input(PageInput::Wheel {
                    x: 300.,
                    y: 300.,
                    dx: 0.,
                    dy: 12.,
                    mods: 0,
                });
                if mixed && i % 2 == 0 {
                    bp.input(PageInput::Move {
                        x: 300. + f64::from(i % 50),
                        y: 300.,
                        buttons: 0,
                    });
                }
                let next = t + Duration::from_micros(8333) * (i + 1);
                while Instant::now() < next {
                    std::thread::sleep(Duration::from_micros(500));
                    tick(&bp, &mut seen);
                }
            }
            let end = ms(t);
            while ms(t) < end + 4000. {
                std::thread::sleep(Duration::from_millis(1));
                tick(&bp, &mut seen);
            }
            let during = seen.iter().filter(|a| **a <= end).count();
            let reached = SCROLLS
                .lock()
                .ok()
                .and_then(|s| s.last().copied())
                .map_or(0., |(at, _)| {
                    at.saturating_duration_since(t).as_secs_f64() * 1e3 - end
                });
            println!(
                "scroll{}: {:.1} fps while scrolling, final position received {reached:.0} ms after the last event",
                if mixed { " + moves" } else { "" },
                during as f64 / (end / 1e3),
            );
        }
        bp.sync(false);
        std::thread::sleep(Duration::from_millis(500));
        #[cfg(feature = "shot")]
        paint(&jpegs);
    }
    rt.block_on(br.close()).ok();
}
