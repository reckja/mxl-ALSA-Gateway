//! Tests against a real libmxl (`LD_LIBRARY_PATH=/opt/mxl/lib cargo test -- --ignored`).
//! They need no sound card and no PTP: the card is simulated.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use mxl_alsa_gateway::engine::{fifo, run_writer, BlockMaker, Port, WriterConfig};
use mxl_alsa_gateway::ids::derive_id;
use mxl_alsa_gateway::metrics::Metrics;
use mxl_alsa_gateway::mxlio::{self, audio_flow_def, domain, writer::WriterInstance};
use mxl_alsa_gateway::timing::{index_at, tai_ns};

const CHANNELS: usize = 2;
const COMMIT: usize = 48;

struct Setup {
    _dir: tempfile::TempDir,
    domain: std::path::PathBuf,
    api: mxlio::Api,
    flow: uuid::Uuid,
    writer: mxl_alsa_gateway::mxlio::writer::SamplesWriter,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let domain_dir = dir.path().join("test.mxl-domain");
    domain::ensure_output_domain(&domain_dir, derive_id("t", "d"), "Test", 200_000_000).unwrap();
    let api = mxlio::load().unwrap();
    let flow = derive_id("t", "flow");
    let def = audio_flow_def(
        flow,
        derive_id("t", "s"),
        derive_id("t", "dev"),
        "Test",
        CHANNELS,
    );
    let instance = Arc::new(WriterInstance::new(api.clone(), &domain_dir).unwrap());
    let writer = instance.create_samples_writer(&def, COMMIT as u32).unwrap();
    Setup {
        _dir: dir,
        domain: domain_dir,
        api,
        flow,
        writer,
    }
}

fn read_back(s: &Setup, head: u64, count: usize) -> Vec<Vec<f32>> {
    let instance =
        mxl::MxlInstance::new(s.api.clone(), &s.domain.display().to_string(), "").unwrap();
    let reader = instance
        .create_flow_reader(&s.flow.to_string())
        .unwrap()
        .to_samples_reader()
        .unwrap();
    let data = reader
        .get_samples(head, count, Duration::from_secs(1))
        .unwrap();
    (0..CHANNELS)
        .map(|c| {
            let (a, b) = data.channel_data(c).unwrap();
            a.iter()
                .chain(b.iter())
                .copied()
                .collect::<Vec<u8>>()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|x| f32::from_le_bytes(*x))
                .collect()
        })
        .collect()
}

#[test]
#[ignore = "needs libmxl"]
fn a_block_written_through_the_sink_reads_back_exactly() {
    let mut s = setup();
    let head = (index_at(tai_ns()) / COMMIT as u64 + 2) * COMMIT as u64;
    let a: Vec<f32> = (0..COMMIT).map(|i| i as f32 / 100.0).collect();
    let b: Vec<f32> = (0..COMMIT).map(|i| -(i as f32) / 100.0).collect();
    mxl_alsa_gateway::engine::BlockSink::write(
        &mut s.writer,
        head,
        COMMIT,
        &[a.clone(), b.clone()],
    )
    .unwrap();
    let got = read_back(&s, head, COMMIT);
    assert_eq!(got[0], a);
    assert_eq!(got[1], b);
}

#[test]
#[ignore = "needs libmxl"]
fn the_writer_loop_keeps_the_head_moving_with_and_without_a_card() {
    let s = setup();
    let metrics = Arc::new(Metrics::default());
    let stop = Arc::new(AtomicBool::new(false));
    let card_ok = Arc::new(AtomicBool::new(true));
    let (mut producer, consumer) = fifo(8192, CHANNELS);
    let maker = BlockMaker::new(consumer, CHANNELS, COMMIT, COMMIT + 48, 48);
    let ports = vec![Port {
        channels: 0..CHANNELS,
        sink: Box::new(s.writer),
    }];
    // a card: 48 frames of a constant every millisecond
    let feeder = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Relaxed) {
                for _ in 0..48 * CHANNELS {
                    let _ = producer.push(0.25);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };
    let runner = {
        let (m, stop, ok) = (metrics.clone(), stop.clone(), card_ok.clone());
        std::thread::spawn(move || {
            run_writer(
                &WriterConfig { commit: COMMIT },
                maker,
                ports,
                &m,
                &ok,
                &stop,
            )
        })
    };
    std::thread::sleep(Duration::from_millis(600));
    let written = metrics.blocks_written.load(Relaxed);
    assert!(written > 300, "blocks written: {written}");
    assert_eq!(metrics.write_errors.load(Relaxed), 0);
    // card lost: blocks keep coming
    card_ok.store(false, Relaxed);
    std::thread::sleep(Duration::from_millis(200));
    assert!(metrics.blocks_written.load(Relaxed) > written + 100);
    stop.store(true, Relaxed);
    runner.join().unwrap();
    feeder.join().unwrap();
}
