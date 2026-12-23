
/// Time and bytes of one recovery pass of one node over idle apps with one file each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bench_recovery_pass() {
    use calimero_node::recovery_disk;
    use calimero_node::system::{Authority, BackupHolder};
    use futures_util::StreamExt as _;

    let count: usize = std::env::var("APPS").unwrap().parse().unwrap();
    let c = Cluster::start_with(3, |cfg| {
        more_fuel(cfg);
        cfg.governance.app_upgrades = Authority::Operator;
    })
    .await;
    let mut f = start_with(c).await;
    let ops = f.c.client(0);
    ops.use_api_key("ops-secret").await;
    let quotas = json!({ "maxAppsPerAccount": count + 10 });
    let _set = ops.ops().quotas_set(typed(quotas), Some(&common::operator_sign)).await.unwrap();
    let bundle = f.node(0).sys(|s| s.apps.records[&f.app].bundle.clone());
    let one = |n: usize| {
        let (cl, bundle) = (&f.clients[0], &bundle);
        async move {
            let new = json!({ "name": format!("a{n}"), "bundle": bundle });
            let mut tries = 0;
            let app = loop {
                match cl.apps().create(typed(new.clone())).await {
                    Ok(made) => break made.app_id,
                    Err(e) => assert!(tries < 20, "{e}"),
                }
                tries += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            let args = json!({ "len": "200000", "seed": n.to_string() });
            for tries in 0.. {
                match cl.apps().call(&app, "putFile", Some(args.clone()), None, None, None).await {
                    Ok(r) => return (app, r.index),
                    Err(e) => assert!(tries < 20, "{e}"),
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            unreachable!()
        }
    };
    let apps: Vec<(String, u64)> = futures_util::stream::iter(1..=count).map(one).buffer_unordered(8).collect().await;
    println!("apps made: {}", apps.len());
    let (_secret, public) = recovery_disk::new_keypair();
    let _set = ops.ops().set_backup_key(&hex::encode(public), Some(&common::operator_sign)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(20)).await;
    let config = f.node(0).config.clone();
    let at = recovery_disk::holder_dir(&config.recovery_dir.clone().unwrap(), &BackupHolder::Operator);
    let on_disk = || {
        let sizes = std::fs::read_dir(&at).into_iter().flatten().flatten().map(|e| e.metadata().unwrap().len());
        sizes.fold((0_u64, 0_u64), |(n, b), size| (n + 1, b + size))
    };
    let io = |field: &str| -> u64 {
        let all = std::fs::read_to_string("/proc/self/io").unwrap();
        all.lines().find_map(|l| l.strip_prefix(field)).unwrap().trim().parse().unwrap()
    };
    for start in ["first", "restarted"] {
        for n in 1..=4 {
            let (read, write) = (io("rchar:"), io("wchar:"));
            let began = std::time::Instant::now();
            let pass = f.node(0).write_recovery().await.unwrap();
            let took = began.elapsed().as_secs_f64() * 1000.0;
            let (files, bytes) = on_disk();
            println!("PASS | {start} {n} | {took:.0} ms | {} written | {:.1} MB read | {:.1} MB written | {files} files, {:.1} MB on disk",
                pass.written, (io("rchar:") - read) as f64 / 1e6, (io("wchar:") - write) as f64 / 1e6, bytes as f64 / 1e6);
        }
        if start == "first" {
            f.c.stop(0).await;
            f.c.nodes[0] = Some(calimero_node::run(config.clone()).await.unwrap());
            crate::harness::poll::until(Duration::from_secs(300), "the apps did not open", || apps.iter().all(|(app, index)| f.node(0).hosted(app).is_some_and(|g| g.applied() >= *index))).await;
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    }
}
