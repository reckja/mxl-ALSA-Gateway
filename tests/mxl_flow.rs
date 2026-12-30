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

#[test]
#[ignore = "needs libmxl"]
fn the_reader_source_reads_what_the_sink_wrote() {
    use mxl_alsa_gateway::engine::BlockSink;
    use mxl_alsa_gateway::mxlio::reader::MxlSource;
    use mxl_alsa_gateway::player::{Source, SourceError};

    let mut s = setup();
    let head = (index_at(tai_ns()) / COMMIT as u64 + 2) * COMMIT as u64;
    let block = |first: u64| -> Vec<Vec<f32>> {
        (0..CHANNELS)
            .map(|c| {
                (0..COMMIT)
                    .map(|i| (first + i as u64) as f32 + c as f32 * 0.5)
                    .collect()
            })
            .collect()
    };
    BlockSink::write(&mut s.writer, head, COMMIT, &block(head - COMMIT as u64)).unwrap();
    BlockSink::write(&mut s.writer, head + COMMIT as u64, COMMIT, &block(head)).unwrap();

    // the right channel count opens, a wrong one is refused
    assert!(MxlSource::open(
        s.api.clone(),
        &s.domain,
        s.flow,
        CHANNELS + 1,
        Duration::from_millis(50)
    )
    .is_err());
    let mut source = MxlSource::open(
        s.api.clone(),
        &s.domain,
        s.flow,
        CHANNELS,
        Duration::from_millis(50),
    )
    .unwrap();
    // [head - COMMIT, head] : one block plus the lookahead sample
    let mut planes = vec![vec![0.0f32; COMMIT + 1]; CHANNELS];
    source.read(head + 1, COMMIT + 1, &mut planes).unwrap();
    for (c, plane) in planes.iter().enumerate() {
        for (i, v) in plane.iter().enumerate() {
            assert_eq!(
                *v,
                (head - COMMIT as u64 + i as u64) as f32 + c as f32 * 0.5
            );
        }
    }
    // nothing has been written that far ahead
    let far = head + 100 * COMMIT as u64;
    assert_eq!(
        source.read(far, COMMIT + 1, &mut planes),
        Err(SourceError::Missed)
    );
    // a flow that does not exist cannot be opened
    assert!(MxlSource::open(
        s.api.clone(),
        &s.domain,
        derive_id("t", "other"),
        CHANNELS,
        Duration::from_millis(50)
    )
    .is_err());
}

#[test]
#[ignore = "needs libmxl"]
fn a_switched_flow_goes_away_and_comes_back_with_the_same_id() {
    use mxl_alsa_gateway::engine::BlockSink;
    use mxl_alsa_gateway::mxlio::writer::SwitchedWriter;

    let dir = tempfile::tempdir().unwrap();
    let domain_dir = dir.path().join("sw.mxl-domain");
    domain::ensure_output_domain(&domain_dir, derive_id("t", "d2"), "Sw", 200_000_000).unwrap();
    let api = mxlio::load().unwrap();
    let flow = derive_id("t", "sw-flow");
    let def = audio_flow_def(
        flow,
        derive_id("t", "s2"),
        derive_id("t", "dev2"),
        "Sw",
        CHANNELS,
    );
    let instance = Arc::new(WriterInstance::new(api.clone(), &domain_dir).unwrap());
    let writer = instance.create_samples_writer(&def, COMMIT as u32).unwrap();
    let gate = Arc::new(AtomicBool::new(true));
    let make = {
        let (instance, def) = (instance.clone(), def.clone());
        Box::new(move || instance.create_samples_writer(&def, COMMIT as u32))
    };
    let mut sw = SwitchedWriter::new(writer, gate.clone(), make);
    let exists = || {
        let reader_instance =
            mxl::MxlInstance::new(api.clone(), &domain_dir.display().to_string(), "").unwrap();
        reader_instance
            .create_flow_reader(&flow.to_string())
            .is_ok()
    };
    let block = vec![vec![0.25f32; COMMIT]; CHANNELS];
    let head = (index_at(tai_ns()) / COMMIT as u64 + 2) * COMMIT as u64;
    sw.write(head, COMMIT, &block).unwrap();
    assert!(exists());
    gate.store(false, Relaxed);
    sw.write(head + COMMIT as u64, COMMIT, &block).unwrap();
    assert!(!exists(), "disabled: the flow is removed");
    gate.store(true, Relaxed);
    sw.write(head + 2 * COMMIT as u64, COMMIT, &block).unwrap();
    assert!(exists(), "enabled: the flow is back with the same id");
}
