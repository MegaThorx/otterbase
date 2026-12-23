//! Measures first-row delay and streaming speed without any interface.
use std::time::Instant;

use otterbase_core::{Core, QueryEvent};

fn main() {
    let url = std::env::var("OTTERBASE_TEST_URL").expect("set OTTERBASE_TEST_URL");
    let core = Core::new().unwrap();
    let session = core.connect(&url).recv_blocking().unwrap().unwrap();
    let sql = "select i, md5(i::text), i * 1.5, now(), i % 3 = 0, null, 'row ' || i, i / 7 \
               from generate_series(1, 1000000) i";
    let started = Instant::now();
    let query = session.execute(sql, usize::MAX);
    let events = query.events();
    let (mut rows, mut bytes, mut first) = (0, 0, None);
    let mut kept = Vec::new();
    while let Ok(event) = events.recv_blocking() {
        match event {
            QueryEvent::Rows(batch) => {
                first.get_or_insert_with(|| started.elapsed());
                rows += batch.rows();
                bytes += batch.size_in_bytes();
                kept.push(batch);
            }
            QueryEvent::Failed(message) => panic!("{message}"),
            _ => {}
        }
    }
    println!(
        "{rows} rows, first after {:?}, all after {:?}, {} MB held",
        first.unwrap(),
        started.elapsed(),
        bytes >> 20
    );
}
