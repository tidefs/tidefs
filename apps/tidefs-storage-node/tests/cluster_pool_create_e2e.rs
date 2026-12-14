// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Multi-node cluster pool create, import, and restart E2E tests (#6604, #6660).
//!
//! Starts multiple storage-node TestServers, connects via live Transport,
//! sends CP01-framed CreateRequests, and verifies PoolLabelV1 labels on disk.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tidefs_cluster::pool_config::{ClusterPlacementPolicy, ClusterRedundancy, FailureDomain};
use tidefs_cluster::pool_protocol::{
    ClusterPoolCreateRequest, ClusterPoolCreateResponse, ClusterPoolImportRequest,
    ClusterPoolImportResponse, ClusterPoolMessage, NodeDeviceSpec,
};
use tidefs_storage_node::server::{StorageNode, StorageNodeConfig};
use tidefs_transport::{NodeInfo, Transport, TransportAddr};

const CLUSTER_POOL_MAGIC: &[u8; 4] = b"CP01";
const TEST_DEVICE_BYTES: u64 =
    tidefs_local_filesystem::DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn pick_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind for port pick");
    l.local_addr().expect("local_addr").port()
}

fn scratch_store_paths(label: &str, count: usize) -> Vec<PathBuf> {
    let base = std::env::temp_dir().join(format!("tidefs-cpc-{label}"));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create scratch dir");
    (0..count).map(|i| base.join(format!("rep{i}"))).collect()
}

fn make_test_device(dir: &std::path::Path, name: &str, size: u64) -> PathBuf {
    let path = dir.join(name);
    let f = std::fs::File::create(&path).expect("create test device file");
    f.set_len(size).expect("set test device size");
    path
}

fn frame_cp01(msg: &ClusterPoolMessage) -> Vec<u8> {
    let payload = msg.encode().expect("encode cluster pool message");
    let mut wire = Vec::with_capacity(4 + payload.len());
    wire.extend_from_slice(CLUSTER_POOL_MAGIC);
    wire.extend_from_slice(&payload);
    wire
}

struct TestServer {
    #[allow(dead_code)]
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    #[allow(dead_code)]
    store_paths: Vec<PathBuf>,
}

impl TestServer {
    fn spawn(node_id: u64, store_paths: Vec<PathBuf>) -> Self {
        Self::spawn_with_import_dir(node_id, store_paths, None)
    }

    fn spawn_with_import_dir(
        node_id: u64,
        store_paths: Vec<PathBuf>,
        pool_lock_dir: Option<PathBuf>,
    ) -> Self {
        let store_paths_clone = store_paths.clone();
        let port = pick_port();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let config = StorageNodeConfig {
            bind_addr: addr,
            node_id,
            store_paths,
            fs_root: None,
            root_auth_key: None,
            member_class: None,
            failure_domain: None,
            membership_bind_addr: None,
            membership_peers: vec![],
            replica_peers: vec![],
            pool_device_paths: Vec::new(),
            pool_lock_dir,
            node_identity: None,
            authority: None,
            ready_file: None,
            drain_timeout_secs: 30,
            cluster_lease_config: None,
            membership_checkpoint_dir: None,
            rdma: false,
            carrier_policy: None,
        };

        let mut node = StorageNode::start(config).expect("start server");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                match node.serve_one() {
                    Ok(()) => {}
                    Err(e) => {
                        if !stop_clone.load(Ordering::Relaxed) {
                            eprintln!("[test-server] serve_one: {e}");
                        }
                    }
                }
            }
            drop(node);
        });

        thread::sleep(Duration::from_millis(50));

        TestServer {
            addr,
            stop,
            store_paths: store_paths_clone,
            handle: Some(handle),
        }
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    #[allow(dead_code)]
    fn store_paths(&self) -> &[PathBuf] {
        &self.store_paths
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn connect_client(
    client: &mut Transport,
    server_node_id: u64,
    server_addr: SocketAddr,
) -> tidefs_transport::SessionId {
    client.add_node(NodeInfo::new(
        server_node_id,
        vec![TransportAddr::Tcp(server_addr)],
        0,
    ));
    let sid = client.connect(server_node_id).expect("connect to server");
    client.perform_handshake(sid).expect("perform handshake");
    sid
}

fn send_create_request(
    client: &mut Transport,
    sid: tidefs_transport::SessionId,
    req: &ClusterPoolCreateRequest,
) -> ClusterPoolCreateResponse {
    let msg = ClusterPoolMessage::CreateRequest(req.clone());
    let wire = frame_cp01(&msg);
    client
        .send_message(sid, &wire)
        .expect("send create request");

    for _ in 0..100 {
        match client.recv_message(sid) {
            Ok(raw) => {
                if raw.len() >= 4 && raw[..4] == *CLUSTER_POOL_MAGIC {
                    let decoded = ClusterPoolMessage::decode(&raw[4..]).expect("decode response");
                    if let ClusterPoolMessage::CreateResponse(resp) = decoded {
                        return resp;
                    }
                }
            }
            Err(tidefs_transport::TransportError::WouldBlock(_)) => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("recv error: {e:?}"),
        }
    }
    panic!("timeout waiting for create response");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn cluster_pool_create_two_nodes_both_succeed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let dev0 = make_test_device(dir.path(), "node1-dev0", TEST_DEVICE_BYTES);
    let dev1 = make_test_device(dir.path(), "node2-dev0", TEST_DEVICE_BYTES);

    let pool_guid: [u8; 16] = [0xA1; 16];
    let pool_name = "twonode-pool";

    let server1 = TestServer::spawn(1, scratch_store_paths("cp2s-s1", 1));
    let server2 = TestServer::spawn(2, scratch_store_paths("cp2s-s2", 1));

    let mut client = Transport::new(9999);
    let sid1 = connect_client(&mut client, 1, server1.addr());
    let sid2 = connect_client(&mut client, 2, server2.addr());

    let req1 = ClusterPoolCreateRequest {
        request_id: 1,
        pool_guid,
        pool_name: pool_name.to_string(),
        target_node_id: 1,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev0.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 0,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 1,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };
    let req2 = ClusterPoolCreateRequest {
        request_id: 1,
        pool_guid,
        pool_name: pool_name.to_string(),
        target_node_id: 2,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev1.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 1,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 2,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };

    let resp1 = send_create_request(&mut client, sid1, &req1);
    let resp2 = send_create_request(&mut client, sid2, &req2);

    assert!(
        resp1.success,
        "node 1 create must succeed: {:?}",
        resp1.error
    );
    assert!(
        resp2.success,
        "node 2 create must succeed: {:?}",
        resp2.error
    );
    assert_eq!(resp1.device_guids.len(), 1);
    assert_eq!(resp2.device_guids.len(), 1);

    // Verify labels via pool-scan.
    let device_paths: Vec<PathBuf> = vec![dev0.clone(), dev1.clone()];
    let scan_results =
        tidefs_pool_scan::scan_labels(&device_paths).expect("scan labels on both devices");
    assert_eq!(scan_results.len(), 2, "should have 2 device scan results");
    for r in &scan_results {
        assert!(
            r.label_valid,
            "label on {} must be valid: {}",
            r.device_path.display(),
            r.label_status
        );
        assert_eq!(r.pool_guid, Some(pool_guid));
        assert_eq!(r.pool_name.as_deref(), Some(pool_name));
    }

    // Explicit server stop before drop.
    server1.stop.store(true, Ordering::Relaxed);
    server2.stop.store(true, Ordering::Relaxed);
}

#[test]
fn cluster_pool_create_one_node_unreachable_fails() {
    let dir = tempfile::tempdir().expect("temp dir");
    let _dev0 = make_test_device(dir.path(), "node1-dev0", TEST_DEVICE_BYTES);

    let server1 = TestServer::spawn(1, scratch_store_paths("cp1u-s1", 1));
    let dead_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), pick_port());

    let mut client = Transport::new(9998);
    client.add_node(NodeInfo::new(
        1,
        vec![TransportAddr::Tcp(server1.addr())],
        0,
    ));
    client.add_node(NodeInfo::new(2, vec![TransportAddr::Tcp(dead_addr)], 0));

    let _sid1 = client.connect(1).expect("connect to node 1");
    client.perform_handshake(_sid1).expect("handshake node 1");

    let result = client.connect(2);
    assert!(result.is_err(), "connect to dead node 2 must fail");

    server1.stop.store(true, Ordering::Relaxed);
}

#[test]
fn cluster_pool_create_duplicate_device_rejected() {
    let dir = tempfile::tempdir().expect("temp dir");
    let dev = make_test_device(dir.path(), "node1-dev0", TEST_DEVICE_BYTES);

    let pool_guid: [u8; 16] = [0xB1; 16];
    let server1 = TestServer::spawn(1, scratch_store_paths("cpdup-s1", 1));
    let mut client = Transport::new(9997);
    let sid1 = connect_client(&mut client, 1, server1.addr());

    // First create succeeds.
    let req = ClusterPoolCreateRequest {
        request_id: 1,
        pool_guid,
        pool_name: "duppool".to_string(),
        target_node_id: 1,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 0,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 1,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };
    let resp1 = send_create_request(&mut client, sid1, &req);
    assert!(
        resp1.success,
        "first create must succeed: {:?}",
        resp1.error
    );

    // Second create on same device path with different pool GUID must fail.
    let req2 = ClusterPoolCreateRequest {
        request_id: 2,
        pool_guid: [0xB2; 16], // different pool GUID
        pool_name: "duppool2".to_string(),
        target_node_id: 1,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 0,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 1,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };
    let resp2 = send_create_request(&mut client, sid1, &req2);
    assert!(!resp2.success, "second create on same device must fail");
    assert!(
        resp2
            .error
            .as_deref()
            .unwrap_or("")
            .contains("DeviceAlreadyLabeled"),
        "error must mention already-labeled device, got: {:?}",
        resp2.error
    );

    server1.stop.store(true, Ordering::Relaxed);
}

#[test]
fn cluster_pool_create_partial_success_one_node_rejects() {
    let dir = tempfile::tempdir().expect("temp dir");
    let dev1 = make_test_device(dir.path(), "node1-dev0", TEST_DEVICE_BYTES);
    let dev2 = make_test_device(dir.path(), "node2-dev0", TEST_DEVICE_BYTES);

    let pool_guid: [u8; 16] = [0xC1; 16];
    let server1 = TestServer::spawn(1, scratch_store_paths("cppart-s1", 1));
    let server2 = TestServer::spawn(2, scratch_store_paths("cppart-s2", 1));

    let mut client = Transport::new(9996);
    let sid1 = connect_client(&mut client, 1, server1.addr());
    let sid2 = connect_client(&mut client, 2, server2.addr());

    // Pre-label dev2 with a conflicting pool GUID so node 2's create will fail.
    {
        let req_pre = ClusterPoolCreateRequest {
            request_id: 0,
            pool_guid: [0xDD; 16], // different GUID
            pool_name: "prelabel".to_string(),
            target_node_id: 2,
            node_devices: vec![NodeDeviceSpec {
                device_path: dev2.to_string_lossy().to_string(),
                local_device_index: 0,
                global_device_index: 1,
                capacity_bytes: TEST_DEVICE_BYTES,
                failure_domain: FailureDomain {
                    device: 0,
                    node: 2,
                    chassis: 0,
                    rack: 0,
                    zone: 0,
                    region: 0,
                },
            }],
            redundancy: ClusterRedundancy::None,
            placement: ClusterPlacementPolicy::Stripe,
            allow_file_devices: true,
        };
        let resp_pre = send_create_request(&mut client, sid2, &req_pre);
        assert!(
            resp_pre.success,
            "pre-label must succeed: {:?}",
            resp_pre.error
        );
    }

    // Now create with target pool GUID: node 1 succeeds, node 2 fails (device already labeled).
    let req1 = ClusterPoolCreateRequest {
        request_id: 1,
        pool_guid,
        pool_name: "partialpool".to_string(),
        target_node_id: 1,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev1.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 0,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 1,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };
    let req2 = ClusterPoolCreateRequest {
        request_id: 1,
        pool_guid,
        pool_name: "partialpool".to_string(),
        target_node_id: 2,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev2.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 1,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 2,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };

    let resp1 = send_create_request(&mut client, sid1, &req1);
    let resp2 = send_create_request(&mut client, sid2, &req2);

    assert!(
        resp1.success,
        "node 1 create must succeed: {:?}",
        resp1.error
    );
    assert!(
        !resp2.success,
        "node 2 create must fail (device already labeled)"
    );
    assert!(
        resp2
            .error
            .as_deref()
            .unwrap_or("")
            .contains("DeviceAlreadyLabeled"),
        "node 2 error must mention already-labeled device, got: {:?}",
        resp2.error
    );

    // Verify node 1's label is discoverable even though the overall quorum would fail.
    let scan_results = tidefs_pool_scan::scan_labels(&[dev1.clone()]).expect("scan node 1");
    assert_eq!(scan_results.len(), 1);
    assert!(scan_results[0].label_valid);
    assert_eq!(scan_results[0].pool_guid, Some(pool_guid));
    assert_eq!(scan_results[0].pool_name.as_deref(), Some("partialpool"));

    // Node 2's device should still have the pre-label GUID, not the new one.
    let scan2 = tidefs_pool_scan::scan_labels(&[dev2.clone()]).expect("scan node 2");
    assert_eq!(scan2.len(), 1);
    assert_eq!(scan2[0].pool_guid, Some([0xDD; 16]));

    server1.stop.store(true, Ordering::Relaxed);
    server2.stop.store(true, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Cluster pool restart / self-assembly tests (#6660)
// ---------------------------------------------------------------------------

/// Helper: send a cluster pool import request and wait for the response.
fn send_import_request(
    client: &mut Transport,
    sid: tidefs_transport::SessionId,
    req: &ClusterPoolImportRequest,
) -> ClusterPoolImportResponse {
    let msg = ClusterPoolMessage::ImportRequest(req.clone());
    let wire = frame_cp01(&msg);
    client
        .send_message(sid, &wire)
        .expect("send import request");

    for _ in 0..100 {
        match client.recv_message(sid) {
            Ok(raw) => {
                if raw.len() >= 4 && raw[..4] == *CLUSTER_POOL_MAGIC {
                    let decoded = ClusterPoolMessage::decode(&raw[4..]).expect("decode response");
                    if let ClusterPoolMessage::ImportResponse(resp) = decoded {
                        return resp;
                    }
                }
            }
            Err(tidefs_transport::TransportError::WouldBlock(_)) => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("recv error: {e:?}"),
        }
    }
    panic!("timeout waiting for import response");
}

#[test]
fn cluster_pool_import_binds_request_guid_to_members() {
    use std::fs;
    use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};
    use tidefs_types_pool_label_core::PoolState;

    let dir = tempfile::tempdir().unwrap();
    let device = make_test_device(dir.path(), "member", TEST_DEVICE_BYTES);
    let actual = [0xC1; 16];
    let other = [0xC2; 16];
    let locks = dir.path().join("locks");
    PoolCreator::create_pool(
        std::slice::from_ref(&device),
        &PoolCreateConfig {
            pool_name: "rpc-import-guid".into(),
            pool_guid: Some(actual),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: true,
        },
    )
    .unwrap();
    let before = fs::read(&device).unwrap();
    let node_id = 1;
    let server = TestServer::spawn_with_import_dir(
        node_id,
        vec![dir.path().join("store")],
        Some(locks.clone()),
    );
    // The existing CP01 route expects the peer to name its own node ID.
    let mut client = Transport::new(node_id);
    let session = connect_client(&mut client, node_id, server.addr());
    let request = |request_id, pool_guid, read_only| ClusterPoolImportRequest {
        request_id,
        pool_guid,
        target_node_id: node_id,
        device_paths: vec![device.to_str().unwrap().to_owned()],
        read_only,
    };
    for (request_id, read_only) in [(1, false), (2, true)] {
        let refused =
            send_import_request(&mut client, session, &request(request_id, other, read_only));
        assert!(!refused.success, "wrong Pool was imported: {refused:?}");
        assert_eq!(refused.request_id, request_id);
        assert_eq!(refused.pool_guid, other);
        assert!(refused.committed_root_epoch.is_none());
        assert!(refused.intent_log_replayed.is_none());
        assert!(
            refused
                .error
                .as_deref()
                .unwrap()
                .contains("not requested Pool"),
            "{refused:?}"
        );
        assert!(!locks.exists() || fs::read_dir(&locks).unwrap().next().is_none());
        assert_eq!(fs::read(&device).unwrap(), before);
    }

    let admitted = send_import_request(&mut client, session, &request(3, actual, false));
    assert!(admitted.success, "{admitted:?}");
    assert_eq!(admitted.request_id, 3);
    assert_eq!(admitted.pool_guid, actual);
    assert!(admitted.committed_root_epoch.is_some());
    let records = fs::read_dir(locks)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].file_name(), "c1".repeat(16).as_str());
    let labels = tidefs_pool_scan::scan_labels(&[device]).unwrap();
    assert_eq!(labels[0].pool_guid, Some(actual));
    assert_eq!(labels[0].pool_state, Some(PoolState::Active));
}


#[test]
fn cluster_pool_import_reports_observed_replay_count() {
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom, Write};
    use tidefs_intent_log::{IntentLogFrame, IntentLogRecord, IntentLogWriter};
    use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};
    use tidefs_pool_scan::PoolLabelReader;

    let pool_guid = [0xC3; 16];
    let mut writer = IntentLogWriter::new(4096);
    for (txg, seq) in [(1, 1), (2, 2)] {
        let frame = IntentLogFrame::new(
            IntentLogRecord::Write {
                ino: 1,
                offset: 0,
                length: 0,
                data_hash: [0; 32],
            },
            txg,
            seq,
        );
        assert!(writer.append_frame(&frame).unwrap().is_none());
    }
    let segment = writer.finish().unwrap().unwrap();

    for (read_only, expected_count) in [(true, 0), (false, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let member = make_test_device(dir.path(), "member", TEST_DEVICE_BYTES);
        PoolCreator::create_pool(
            std::slice::from_ref(&member),
            &PoolCreateConfig {
                pool_name: "rpc-import-replay-count".into(),
                pool_guid: Some(pool_guid),
                redundancy: RedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: true,
            },
        )
        .unwrap();
        let label = PoolLabelReader::read_label(&member).unwrap().unwrap();
        assert_eq!(label.commit_group, 1);
        // Change only the intent-log extent in the fixture's VRBT v1 block.
        // Userspace recovers epoch 1 independently from the commit records.
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&member)
            .unwrap();
        let vrbt_offset = label.system_area_pointer + 3 * 4096;
        let data_offset = TEST_DEVICE_BYTES / 2;
        let mut vrbt = [0; 88];
        file.seek(SeekFrom::Start(vrbt_offset)).unwrap();
        file.read_exact(&mut vrbt).unwrap();
        let initial = tidefs_pool_import::decode_vrbt(&vrbt).expect("initial committed-root block");
        assert_eq!(initial.intent_log_tail, 0);
        vrbt[40..48].copy_from_slice(&data_offset.to_le_bytes());
        vrbt[48..56].copy_from_slice(&(segment.len() as u64).to_le_bytes());
        let hash = blake3::hash(&vrbt[..56]);
        vrbt[56..].copy_from_slice(hash.as_bytes());
        file.seek(SeekFrom::Start(data_offset)).unwrap();
        file.write_all(&segment).unwrap();
        file.seek(SeekFrom::Start(vrbt_offset)).unwrap();
        file.write_all(&vrbt).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let node_id = 1;
        let server = TestServer::spawn_with_import_dir(
            node_id,
            vec![dir.path().join("store")],
            Some(dir.path().join("locks")),
        );
        let mut client = Transport::new(node_id);
        let session = connect_client(&mut client, node_id, server.addr());
        let response = send_import_request(
            &mut client,
            session,
            &ClusterPoolImportRequest {
                request_id: 1,
                pool_guid,
                target_node_id: node_id,
                device_paths: vec![member.to_str().unwrap().to_owned()],
                read_only,
            },
        );
        assert!(response.success, "{response:?}");
        assert_eq!(response.committed_root_epoch, Some(1));
        assert_eq!(
            response.intent_log_replayed,
            Some(expected_count),
            "import replay count did not match the observed records (read_only={read_only})",
        );
    }
}


#[test]
fn cluster_pool_create_import_and_restart_reimport() {
    check_cluster_pool_restart_order([1, 2]);
}

#[test]
fn cluster_pool_restart_varied_order_nodes_reimport() {
    check_cluster_pool_restart_order([2, 1]);
}

fn check_cluster_pool_restart_order(restart_order: [u64; 2]) {
    use tidefs_types_pool_label_core::PoolState;

    let dir = tempfile::tempdir().expect("temp dir");
    let pool_guid = [0xE1; 16];
    let pool_name = "restart-pool";
    let devices = [
        make_test_device(dir.path(), "node1-dev0", TEST_DEVICE_BYTES),
        make_test_device(dir.path(), "node2-dev0", TEST_DEVICE_BYTES),
    ];
    let launch = |node_id, phase| {
        // CP01 leaves a successful import record. Isolate each simulated
        // node's claims, and use fresh claim state at restart. This test
        // checks root recovery, not stale-claim takeover.
        TestServer::spawn_with_import_dir(
            node_id,
            vec![dir.path().join(format!("store-{node_id}"))],
            Some(dir.path().join(format!("locks-{phase}-{node_id}"))),
        )
    };
    let import_local = |server: &TestServer, node_id, member: &Path| {
        let mut client = Transport::new(node_id);
        let session = connect_client(&mut client, node_id, server.addr());
        let response = send_import_request(
            &mut client,
            session,
            &ClusterPoolImportRequest {
                request_id: 2,
                pool_guid,
                target_node_id: node_id,
                device_paths: vec![member.to_str().unwrap().to_owned()],
                read_only: false,
            },
        );
        assert!(response.success, "node {node_id} import: {response:?}");
        assert_eq!(response.request_id, 2);
        assert_eq!(response.node_id, node_id);
        assert_eq!(response.pool_guid, pool_guid);
        response.committed_root_epoch.expect("committed root epoch")
    };

    let servers = [launch(1, "initial"), launch(2, "initial")];
    let mut creator = Transport::new(9995);
    let mut original_epochs = [0; 2];
    for (index, (server, member)) in servers.iter().zip(&devices).enumerate() {
        let node_id = index as u64 + 1;
        let session = connect_client(&mut creator, node_id, server.addr());
        let response = send_create_request(
            &mut creator,
            session,
            &ClusterPoolCreateRequest {
                request_id: 1,
                pool_guid,
                pool_name: pool_name.into(),
                target_node_id: node_id,
                node_devices: vec![NodeDeviceSpec {
                    device_path: member.to_str().unwrap().to_owned(),
                    local_device_index: 0,
                    global_device_index: index as u32,
                    capacity_bytes: TEST_DEVICE_BYTES,
                    failure_domain: FailureDomain {
                        device: 0,
                        node: node_id,
                        chassis: 0,
                        rack: 0,
                        zone: 0,
                        region: 0,
                    },
                }],
                redundancy: ClusterRedundancy::None,
                placement: ClusterPlacementPolicy::Stripe,
                allow_file_devices: true,
            },
        );
        assert!(response.success, "node {node_id} create: {response:?}");
        original_epochs[index] = import_local(server, node_id, member);
    }
    drop(creator);
    drop(servers); // Join both server threads before restarting either node.

    let labels = tidefs_pool_scan::scan_labels(&devices).expect("scan after stop");
    assert_eq!(labels.len(), 2);
    for label in labels {
        assert!(label.label_valid, "{}", label.label_status);
        assert_eq!(label.pool_guid, Some(pool_guid));
        assert_eq!(label.pool_name.as_deref(), Some(pool_name));
        assert_eq!(label.pool_state, Some(PoolState::Active));
    }

    // Both nodes share a clustered Pool UUID, but their independently
    // created local members are not one local roster.
    let mut restarted = Vec::new();
    for node_id in restart_order {
        let index = node_id as usize - 1;
        let server = launch(node_id, "restart");
        assert_eq!(
            import_local(&server, node_id, &devices[index]),
            original_epochs[index],
            "node {node_id} must recover its committed root after restart",
        );
        restarted.push(server);
    }
}

// ---------------------------------------------------------------------------
// Cluster self-assembly failure-case tests (#6660)
// ---------------------------------------------------------------------------

#[test]
fn cluster_pool_import_fails_on_unlabeled_device_after_restart() {
    // Verify that after pool creation on node 1 only, scanning node 2's
    // unlabeled device fails and import across both devices is refused.
    // This proves the cluster doesn't silently accept partial state.
    let dir = tempfile::tempdir().expect("temp dir");
    let dev0 = make_test_device(dir.path(), "node1-dev0", TEST_DEVICE_BYTES);
    let dev1 = make_test_device(dir.path(), "node2-dev0", TEST_DEVICE_BYTES);

    let pool_guid: [u8; 16] = [0xF1; 16];

    let server1 = TestServer::spawn(1, scratch_store_paths("cpfail-s1", 1));

    let mut client = Transport::new(9994);
    let sid1 = connect_client(&mut client, 1, server1.addr());

    // Only create pool on node 1. Node 2's device stays unlabeled.
    let req = ClusterPoolCreateRequest {
        request_id: 1,
        pool_guid,
        pool_name: "partial-pool".to_string(),
        target_node_id: 1,
        node_devices: vec![NodeDeviceSpec {
            device_path: dev0.to_string_lossy().to_string(),
            local_device_index: 0,
            global_device_index: 0,
            capacity_bytes: TEST_DEVICE_BYTES,
            failure_domain: FailureDomain {
                device: 0,
                node: 1,
                chassis: 0,
                rack: 0,
                zone: 0,
                region: 0,
            },
        }],
        redundancy: ClusterRedundancy::None,
        placement: ClusterPlacementPolicy::Stripe,
        allow_file_devices: true,
    };
    let resp = send_create_request(&mut client, sid1, &req);
    assert!(resp.success, "node 1 create: {:?}", resp.error);

    drop(client);
    drop(server1);

    // After shutdown: scan both devices. The unlabeled one must fail scan.
    let scan_both = tidefs_pool_scan::scan_labels(&[dev0.clone(), dev1.clone()]);
    // scan_labels succeeds even when some devices are unlabeled — it reports
    // per-device results and the unlabeled one has label_valid=false.
    assert!(scan_both.is_ok(), "scan must complete");
    let scan = scan_both.unwrap();
    assert_eq!(scan.len(), 2);
    assert!(scan[0].label_valid, "node 1 device must be labeled");
    assert!(
        !scan[1].label_valid,
        "node 2 device must report unlabeled after restart"
    );
    assert!(
        scan[1].label_status.contains("NoPoolLabel")
            || scan[1].label_status.contains("no pool label")
            || scan[1].label_status.contains("not a TideFS device")
            || scan[1].label_status.contains("no label"),
        "unlabeled device status must be explicit: {}",
        scan[1].label_status
    );

    let locks = dir.path().join("import-locks");
    let before = [std::fs::read(&dev0).unwrap(), std::fs::read(&dev1).unwrap()];
    let refused =
        tidefs_pool_import::pool_import(&[dev0.clone(), dev1.clone()], &locks, false, None, None)
            .unwrap_err();
    assert!(
        matches!(refused, tidefs_pool_import::ImportError::Assembly { msg }
        if msg.contains("every supplied device to be a selected Pool member"))
    );
    assert!(!locks.exists());
    assert_eq!(std::fs::read(&dev0).unwrap(), before[0]);
    assert_eq!(std::fs::read(&dev1).unwrap(), before[1]);

    // Node 1's labeled device alone imports fine (safe partial recovery).
    let single_import = tidefs_pool_import::pool_import(
        &[dev0.clone()],
        &dir.path().join("import-locks-ok"),
        false,
        None,
        None,
    );
    assert!(
        single_import.is_ok(),
        "node 1 alone must import successfully"
    );
    assert_eq!(single_import.unwrap().config.pool_uuid, pool_guid);
}

#[test]
fn cluster_pool_import_refuses_mismatched_guid_after_restart() {
    // Create two pools with different GUIDs on separate devices, then
    // attempt to import them as a single pool. The import must explicitly
    // refuse with a GUID mismatch rather than silently importing one.
    let dir = tempfile::tempdir().expect("temp dir");
    let dev_a = make_test_device(dir.path(), "nodeA-dev0", TEST_DEVICE_BYTES);
    let dev_b = make_test_device(dir.path(), "nodeB-dev0", TEST_DEVICE_BYTES);

    let guid_a: [u8; 16] = [0xAA; 16];
    let guid_b: [u8; 16] = [0xBB; 16];

    let server1 = TestServer::spawn(1, scratch_store_paths("cpmism-s1", 1));
    let server2 = TestServer::spawn(2, scratch_store_paths("cpmism-s2", 1));

    let mut client = Transport::new(9993);
    let sid1 = connect_client(&mut client, 1, server1.addr());
    let sid2 = connect_client(&mut client, 2, server2.addr());

    // Create pool A on node 1.
    let resp_a = send_create_request(
        &mut client,
        sid1,
        &ClusterPoolCreateRequest {
            request_id: 1,
            pool_guid: guid_a,
            pool_name: "pool-a".to_string(),
            target_node_id: 1,
            node_devices: vec![NodeDeviceSpec {
                device_path: dev_a.to_string_lossy().to_string(),
                local_device_index: 0,
                global_device_index: 0,
                capacity_bytes: TEST_DEVICE_BYTES,
                failure_domain: FailureDomain {
                    device: 0,
                    node: 1,
                    chassis: 0,
                    rack: 0,
                    zone: 0,
                    region: 0,
                },
            }],
            redundancy: ClusterRedundancy::None,
            placement: ClusterPlacementPolicy::Stripe,
            allow_file_devices: true,
        },
    );
    assert!(resp_a.success, "pool A create: {:?}", resp_a.error);

    // Create pool B on node 2.
    let resp_b = send_create_request(
        &mut client,
        sid2,
        &ClusterPoolCreateRequest {
            request_id: 1,
            pool_guid: guid_b,
            pool_name: "pool-b".to_string(),
            target_node_id: 2,
            node_devices: vec![NodeDeviceSpec {
                device_path: dev_b.to_string_lossy().to_string(),
                local_device_index: 0,
                global_device_index: 0,
                capacity_bytes: TEST_DEVICE_BYTES,
                failure_domain: FailureDomain {
                    device: 0,
                    node: 2,
                    chassis: 0,
                    rack: 0,
                    zone: 0,
                    region: 0,
                },
            }],
            redundancy: ClusterRedundancy::None,
            placement: ClusterPlacementPolicy::Stripe,
            allow_file_devices: true,
        },
    );
    assert!(resp_b.success, "pool B create: {:?}", resp_b.error);

    drop(client);
    drop(server1);
    drop(server2);

    // Neither member of a mixed-Pool selection may be activated.
    let locks = dir.path().join("import-locks");
    let before = [
        std::fs::read(&dev_a).unwrap(),
        std::fs::read(&dev_b).unwrap(),
    ];
    let refused =
        tidefs_pool_import::pool_import(&[dev_a.clone(), dev_b.clone()], &locks, false, None, None)
            .unwrap_err();
    assert!(
        matches!(refused, tidefs_pool_import::ImportError::SuperblockDisagreement { field, .. }
        if field == "pool_uuid")
    );
    assert!(!locks.exists());
    assert_eq!(std::fs::read(&dev_a).unwrap(), before[0]);
    assert_eq!(std::fs::read(&dev_b).unwrap(), before[1]);
}
