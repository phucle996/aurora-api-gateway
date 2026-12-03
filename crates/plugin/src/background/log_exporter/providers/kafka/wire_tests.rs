use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use aurora_engine::HttpMethod;
use aurora_etp::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpRegistry, EtpTransportSecurity};
use aurora_observability::ResponseSource;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

struct MockMetadataBehavior {
    brokers: Vec<(i32, String, u16)>,
    topic_error: i16,
    partitions: Vec<(i32, i32, i16)>,
}

fn build_metadata_response_bytes(cid: i32, topic: &str, m: &MockMetadataBehavior) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&cid.to_be_bytes());
    body.extend_from_slice(&0i32.to_be_bytes());
    body.extend_from_slice(&(m.brokers.len() as i32).to_be_bytes());
    for (node_id, host, port) in &m.brokers {
        body.extend_from_slice(&node_id.to_be_bytes());
        protocol::write_string(&mut body, host);
        body.extend_from_slice(&(*port as i32).to_be_bytes());
        protocol::write_nullable_string(&mut body, None);
    }
    protocol::write_nullable_string(&mut body, Some("mock-cluster"));
    body.extend_from_slice(&1i32.to_be_bytes());
    body.extend_from_slice(&1i32.to_be_bytes()); // topics_count
    body.extend_from_slice(&m.topic_error.to_be_bytes());
    protocol::write_string(&mut body, topic);
    body.push(0); // is_internal
    body.extend_from_slice(&(m.partitions.len() as i32).to_be_bytes());
    for &(pid, leader_id, err) in &m.partitions {
        body.extend_from_slice(&err.to_be_bytes());
        body.extend_from_slice(&pid.to_be_bytes());
        body.extend_from_slice(&leader_id.to_be_bytes());
        body.extend_from_slice(&0i32.to_be_bytes()); // replicas
        body.extend_from_slice(&0i32.to_be_bytes()); // isr
    }
    protocol::wrap_framed_request(body)
}

fn parse_produce_partitions(mut cur: &[u8]) -> Vec<(i32, i32)> {
    let _trans_id = protocol::read_nullable_string(&mut cur).unwrap();
    let _acks = protocol::read_i16(&mut cur).unwrap();
    let _timeout = protocol::read_i32(&mut cur).unwrap();
    let topic_cnt = protocol::read_i32(&mut cur).unwrap();
    let mut out = Vec::new();
    for _ in 0..topic_cnt {
        let _topic = protocol::read_string(&mut cur).unwrap();
        let part_cnt = protocol::read_i32(&mut cur).unwrap();
        for _ in 0..part_cnt {
            let pid = protocol::read_i32(&mut cur).unwrap();
            let batch_len = protocol::read_i32(&mut cur).unwrap() as usize;
            let batch = &cur[..batch_len];
            cur = &cur[batch_len..];
            let records_count = i32::from_be_bytes([batch[57], batch[58], batch[59], batch[60]]);
            out.push((pid, records_count));
        }
    }
    out
}

fn build_produce_response_bytes(cid: i32, topic: &str, parts: &[(i32, i16)]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&cid.to_be_bytes());
    body.extend_from_slice(&1i32.to_be_bytes());
    protocol::write_string(&mut body, topic);
    body.extend_from_slice(&(parts.len() as i32).to_be_bytes());
    for &(pid, err) in parts {
        body.extend_from_slice(&pid.to_be_bytes());
        body.extend_from_slice(&err.to_be_bytes());
        body.extend_from_slice(&0i64.to_be_bytes());
        body.extend_from_slice(&(-1i64).to_be_bytes());
        body.extend_from_slice(&0i64.to_be_bytes());
    }
    body.extend_from_slice(&0i32.to_be_bytes());
    protocol::wrap_framed_request(body)
}

fn spawn_mock_broker<FMeta, FProd>(
    listener: TcpListener,
    on_metadata: FMeta,
    on_produce: FProd,
) -> tokio::task::JoinHandle<()>
where
    FMeta: Fn(bool) -> MockMetadataBehavior + Send + Sync + 'static,
    FProd: Fn(i32, i32) -> i16 + Send + Sync + 'static,
{
    let on_metadata = Arc::new(on_metadata);
    let on_produce = Arc::new(on_produce);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let on_meta = Arc::clone(&on_metadata);
            let on_prod = Arc::clone(&on_produce);
            tokio::spawn(async move {
                loop {
                    let mut len_buf = [0u8; 4];
                    if sock.read_exact(&mut len_buf).await.is_err() {
                        break;
                    }
                    let len = i32::from_be_bytes(len_buf) as usize;
                    let mut body = vec![0u8; len];
                    if sock.read_exact(&mut body).await.is_err() {
                        break;
                    }
                    let mut cur = body.as_slice();
                    let api_key = protocol::read_i16(&mut cur).unwrap();
                    let _api_ver = protocol::read_i16(&mut cur).unwrap();
                    let cid = protocol::read_i32(&mut cur).unwrap();
                    let _client_id = protocol::read_string(&mut cur).unwrap();

                    match api_key {
                        protocol::API_KEY_METADATA => {
                            let topic_cnt = protocol::read_i32(&mut cur).unwrap();
                            assert_eq!(topic_cnt, 1);
                            let topic = protocol::read_string(&mut cur).unwrap();
                            let allow_auto = protocol::read_u8(&mut cur).unwrap() != 0;
                            let meta = on_meta(allow_auto);
                            let resp = build_metadata_response_bytes(cid, &topic, &meta);
                            if sock.write_all(&resp).await.is_err() {
                                break;
                            }
                        }
                        protocol::API_KEY_PRODUCE => {
                            let mut c2 = cur;
                            let _t = protocol::read_nullable_string(&mut c2).unwrap();
                            let _acks = protocol::read_i16(&mut c2).unwrap();
                            let _to = protocol::read_i32(&mut c2).unwrap();
                            let _tc = protocol::read_i32(&mut c2).unwrap();
                            let topic = protocol::read_string(&mut c2).unwrap();
                            let parts = parse_produce_partitions(cur);
                            let results: Vec<(i32, i16)> = parts
                                .into_iter()
                                .map(|(pid, cnt)| (pid, on_prod(pid, cnt)))
                                .collect();
                            let resp = build_produce_response_bytes(cid, &topic, &results);
                            if sock.write_all(&resp).await.is_err() {
                                break;
                            }
                        }
                        other => panic!("Unexpected Kafka API key {other}"),
                    }
                }
            });
        }
    })
}

async fn make_kafka_etp(seed_port: u16) -> Arc<EtpInstance> {
    let entry = EtpEntryConfig {
        id: "kafka-cluster".into(),
        kind: EtpKind::Kafka,
        security: EtpTransportSecurity::Plain,
        pool: EtpPoolSettings::default(),
        tls: None,
        settings: serde_json::json!({
            "brokers": [format!("127.0.0.1:{seed_port}")],
            "client_id": "aurora-test"
        }),
    };
    let reg = aurora_etp::registry::reconcile(&EtpRegistry::default(), &[entry], 0)
        .await
        .unwrap();
    Arc::clone(reg.entries.get("kafka-cluster").unwrap())
}

fn make_test_records(n: usize) -> Vec<TelemetryRecord> {
    (0..n)
        .map(|i| {
            let mut r = TelemetryRecord::zeroed();
            r.request_id = (i + 1) as u64;
            r.ingress_time_nanos = 1_700_000_000_000_000_000 + (i as u64) * 1_000_000;
            r.http_status = 200;
            r.response_source = ResponseSource::Upstream;
            r.method = HttpMethod::Get;
            r.set_url("/kafka-test");
            r
        })
        .collect()
}

#[tokio::test]
async fn test_multi_broker_leader_routing_and_auto_topic_creation() {
    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p1 = l1.local_addr().unwrap().port();
    let p2 = l2.local_addr().unwrap().port();

    let meta_calls = Arc::new(AtomicUsize::new(0));
    let b1_produced = Arc::new(Mutex::new(Vec::<(i32, i32)>::new()));
    let b2_produced = Arc::new(Mutex::new(Vec::<(i32, i32)>::new()));

    let h1 = spawn_mock_broker(
        l1,
        {
            let meta_calls = Arc::clone(&meta_calls);
            move |allow_auto| {
                assert!(
                    allow_auto,
                    "Metadata v4 must request allow_auto_topic_creation=1"
                );
                let n = meta_calls.fetch_add(1, Ordering::Relaxed);
                let brokers = vec![(1, "127.0.0.1".into(), p1), (2, "127.0.0.1".into(), p2)];
                if n == 0 {
                    MockMetadataBehavior {
                        brokers,
                        topic_error: 5, // LEADER_NOT_AVAILABLE on first create
                        partitions: vec![],
                    }
                } else {
                    MockMetadataBehavior {
                        brokers,
                        topic_error: 0,
                        partitions: vec![(0, 1, 0), (1, 2, 0)],
                    }
                }
            }
        },
        {
            let b1_produced = Arc::clone(&b1_produced);
            move |pid, cnt| {
                b1_produced.lock().unwrap().push((pid, cnt));
                0
            }
        },
    );
    let h2 = spawn_mock_broker(
        l2,
        move |_| MockMetadataBehavior {
            brokers: vec![(1, "127.0.0.1".into(), p1), (2, "127.0.0.1".into(), p2)],
            topic_error: 0,
            partitions: vec![(0, 1, 0), (1, 2, 0)],
        },
        {
            let b2_produced = Arc::clone(&b2_produced);
            move |pid, cnt| {
                b2_produced.lock().unwrap().push((pid, cnt));
                0
            }
        },
    );

    let etp = make_kafka_etp(p1).await;
    let cfg = KafkaTargetConfig {
        etp_id: "kafka-cluster".into(),
        topic: "auto-logs".into(),
        format: KafkaLogFormat::Json,
        compression: CompressionCodec::None,
        acks: KafkaAckMode::Leader,
        partitioner: PartitionStrategy::RoundRobin,
        flush_interval_ms: 100,
        max_batch_size: 1000,
        request_timeout_ms: 2000,
        metadata_refresh_ms: 300_000,
    };
    let mut wire = KafkaWireState::new(etp, &cfg).unwrap();
    let records = make_test_records(4);
    let shipped = wire.produce_records(&records).await.unwrap();

    assert_eq!(shipped, 4);
    assert_eq!(meta_calls.load(Ordering::Relaxed), 2);
    assert_eq!(*b1_produced.lock().unwrap(), vec![(0, 2)]);
    assert_eq!(*b2_produced.lock().unwrap(), vec![(1, 2)]);

    h1.abort();
    h2.abort();
}

#[tokio::test]
async fn test_multi_broker_leader_failover_retry_on_not_leader() {
    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p1 = l1.local_addr().unwrap().port();
    let p2 = l2.local_addr().unwrap().port();

    let meta_calls = Arc::new(AtomicUsize::new(0));
    let b1_produced = Arc::new(Mutex::new(Vec::<(i32, i32)>::new()));
    let b2_attempts = Arc::new(AtomicUsize::new(0));

    let h1 = spawn_mock_broker(
        l1,
        {
            let meta_calls = Arc::clone(&meta_calls);
            move |_| {
                let n = meta_calls.fetch_add(1, Ordering::Relaxed);
                let brokers = vec![(1, "127.0.0.1".into(), p1), (2, "127.0.0.1".into(), p2)];
                if n == 0 {
                    MockMetadataBehavior {
                        brokers,
                        topic_error: 0,
                        partitions: vec![(0, 1, 0), (1, 2, 0)],
                    }
                } else {
                    MockMetadataBehavior {
                        brokers,
                        topic_error: 0,
                        partitions: vec![(0, 1, 0), (1, 1, 0)],
                    }
                }
            }
        },
        {
            let b1_produced = Arc::clone(&b1_produced);
            move |pid, cnt| {
                b1_produced.lock().unwrap().push((pid, cnt));
                0
            }
        },
    );
    let h2 = spawn_mock_broker(
        l2,
        move |_| panic!("metadata should only hit seed broker"),
        {
            let b2_attempts = Arc::clone(&b2_attempts);
            move |pid, _cnt| {
                assert_eq!(pid, 1);
                b2_attempts.fetch_add(1, Ordering::Relaxed);
                6 // NOT_LEADER_OR_FOLLOWER
            }
        },
    );

    let etp = make_kafka_etp(p1).await;
    let cfg = KafkaTargetConfig {
        etp_id: "kafka-cluster".into(),
        topic: "failover-logs".into(),
        format: KafkaLogFormat::Json,
        compression: CompressionCodec::None,
        acks: KafkaAckMode::Leader,
        partitioner: PartitionStrategy::RoundRobin,
        flush_interval_ms: 100,
        max_batch_size: 1000,
        request_timeout_ms: 2000,
        metadata_refresh_ms: 300_000,
    };
    let mut wire = KafkaWireState::new(etp, &cfg).unwrap();
    let records = make_test_records(4);
    let shipped = wire.produce_records(&records).await.unwrap();

    assert_eq!(shipped, 4);
    assert_eq!(b2_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(meta_calls.load(Ordering::Relaxed), 2);
    // Round 0 sent partition 0 (2 recs) to b1; Round 1 re-bucketed the 2 failed records
    // across refreshed partitions (0 -> b1, 1 -> b1), delivering 1 + 1 = 2 to b1 (total 4).
    assert_eq!(*b1_produced.lock().unwrap(), vec![(0, 2), (0, 1), (1, 1)]);

    h1.abort();
    h2.abort();
}
