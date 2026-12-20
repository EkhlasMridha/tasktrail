//! The board view's bench (PLAN-34 34.5, 34.3.9): building it at 1,000 and 10,000 cards,
//! one card changed, a filter letter, and a cursor key's look at the cached view.

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use tasktrail_client::app::App;
use tasktrail_client::board::fixtures::sample;
use tasktrail_client::keys::{Key, KeyCode};
use tasktrail_proto::{DaemonMsg, ProjectView};

fn app_with(cards: usize) -> App {
    let m = sample(cards);
    let mut app = App::new(Some("/r".into()), None);
    app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: m.meta.clone(), boards: m.boards.clone(), cards: m.cards.values().cloned().collect() } });
    app
}

fn board(c: &mut Criterion) {
    for cards in [1_000usize, 10_000] {
        let m = sample(cards);
        c.bench_function(&format!("build {cards}"), |b| b.iter(|| black_box(m.columns(""))));
        c.bench_function(&format!("filter letter {cards}"), |b| b.iter(|| black_box(m.columns("task 12"))));
        let mut app = app_with(cards);
        let card = m.cards.values().next().cloned().unwrap();
        c.bench_function(&format!("one card changed {cards}"), |b| {
            b.iter(|| {
                app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: card.clone() });
                black_box(app.columns());
            })
        });
        let mut app = app_with(cards);
        c.bench_function(&format!("cursor key {cards}"), |b| {
            b.iter(|| {
                app.on_key(Key::plain(KeyCode::Char('j')));
                black_box(app.columns());
            })
        });
    }
}

criterion_group!(benches, board);
criterion_main!(benches);
