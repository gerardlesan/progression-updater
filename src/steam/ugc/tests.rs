    use super::elf::discover_steam_utils_symbol;
    use super::*;
    use crate::platform::paths::Config;
    use crate::util::fs::find_about_xml;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn discovers_ugc_symbol_from_installed_rimworld_if_present() {
        let paths = Config::default().resolve_paths();
        if paths.steam_api_lib_path.is_file() {
            let sym = discover_steam_ugc_symbol(&paths.steam_api_lib_path).unwrap();
            assert!(
                sym.starts_with("SteamAPI_SteamUGC_v"),
                "unexpected symbol {sym}"
            );
            let utils_sym = discover_steam_utils_symbol(&paths.steam_api_lib_path).unwrap();
            assert!(
                utils_sym.starts_with("SteamAPI_SteamUtils_v"),
                "unexpected utils symbol {utils_sym}"
            );
        }
    }

    struct FakeBackend {
        log: RefCell<Vec<String>>,
    }

    impl UgcBackend for FakeBackend {
        fn tick(&self) {
            self.log.borrow_mut().push("tick".into());
        }
        fn subscribe(&self, id: u64) -> u64 {
            self.log.borrow_mut().push(format!("sub {id}"));
            1000 + id
        }
        fn unsubscribe(&self, id: u64) -> u64 {
            self.log.borrow_mut().push(format!("unsub {id}"));
            2000 + id
        }
        fn poll_api_call(&self, handle: u64, kind: ApiCallKind) -> ApiCallStatus {
            match (handle, kind) {
                (1007, ApiCallKind::Subscribe) => ApiCallStatus::Ok,
                (1008, ApiCallKind::Subscribe) => ApiCallStatus::Pending,
                (2009, ApiCallKind::Unsubscribe) => ApiCallStatus::Failed(20),
                _ => ApiCallStatus::Unavailable,
            }
        }
        fn download(&self, id: u64) -> bool {
            id == 7
        }
        fn state(&self, id: u64) -> u32 {
            if id == 7 { ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED } else { 0 }
        }
        fn info(&self, id: u64) -> Option<(u64, u64)> {
            (id == 7).then_some((40, 100))
        }
    }

    #[test]
    fn published_file_sub_result_matches_steamworks_packing() {
        #[cfg(not(windows))]
        assert_eq!(std::mem::size_of::<PublishedFileSubResult>(), 12);
        #[cfg(windows)]
        assert_eq!(std::mem::size_of::<PublishedFileSubResult>(), 16);
    }

    #[test]
    fn helper_protocol_round_trips_every_request() {
        let backend = FakeBackend { log: RefCell::new(Vec::new()) };
        let input = concat!(
            "subb 7 8\n",
            "unsubb 9\n",
            "dlb 7 8\n",
            "poll 7 8\n",
            "calls 1007:s 1008:s 2009:u 99:s\n",
            "bogus\n",
            "subb x\n",
        );
        let mut out = Vec::new();
        serve(&backend, input.as_bytes(), &mut out).unwrap();
        // libsteam_api chatter may share the pipe, even glued to the front of a reply.
        let out = format!(
            "Setting breakpad minidump AppID = 294100\nSteamInternal_{}",
            String::from_utf8(out).unwrap()
        );
        let replies: Vec<_> = out.lines().filter_map(parse_reply).collect();
        assert_eq!(
            replies,
            vec![
                Ok("1007 1008".into()),
                Ok("2009".into()),
                Ok("10".into()),
                Ok("5:40/100 0:-".into()),
                Ok("o p f20 n".into()),
                Err("unknown request `bogus`".into()),
                Err("`subb` needs numeric workshop IDs".into()),
            ]
        );
        assert_eq!(
            *backend.log.borrow(),
            ["sub 7", "sub 8", "tick", "unsub 9", "tick", "tick", "tick", "tick"]
        );
    }

    struct MockConcurrentOps {
        workshop_dir: PathBuf,
        sub_batches: RefCell<Vec<Vec<u64>>>,
        unsub_batches: RefCell<Vec<Vec<u64>>>,
        dl_batches: RefCell<Vec<Vec<u64>>>,
        call_poll_count: RefCell<usize>,
        next_handle: RefCell<u64>,
        handle_to_wid: RefCell<HashMap<u64, u64>>,
        fail_first_sub_wid: Option<u64>,
        perm_fail_sub_wid: Option<(u64, i32)>,
        zero_handle_wid: Option<u64>,
        failed_once: RefCell<bool>,
        broken_after_calls: Option<usize>,
        poll_count: RefCell<usize>,
    }

    impl MockConcurrentOps {
        fn new(workshop_dir: PathBuf) -> Self {
            Self {
                workshop_dir,
                sub_batches: RefCell::new(Vec::new()),
                unsub_batches: RefCell::new(Vec::new()),
                dl_batches: RefCell::new(Vec::new()),
                call_poll_count: RefCell::new(0),
                next_handle: RefCell::new(100),
                handle_to_wid: RefCell::new(HashMap::new()),
                fail_first_sub_wid: None,
                perm_fail_sub_wid: None,
                zero_handle_wid: None,
                failed_once: RefCell::new(false),
                broken_after_calls: None,
                poll_count: RefCell::new(0),
            }
        }
    }

    impl UgcOps for MockConcurrentOps {
        fn is_broken(&self) -> bool {
            self.broken_after_calls
                .is_some_and(|limit| *self.poll_count.borrow() >= limit)
        }

        fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.sub_batches.borrow_mut().push(wids.to_vec());
            wids.iter()
                .map(|&wid| {
                    if self.zero_handle_wid == Some(wid) {
                        return 0;
                    }
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    let handle = *h;
                    self.handle_to_wid.borrow_mut().insert(handle, wid);
                    handle
                })
                .collect()
        }

        fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.unsub_batches.borrow_mut().push(wids.to_vec());
            wids.iter()
                .map(|&wid| {
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    let handle = *h;
                    self.handle_to_wid.borrow_mut().insert(handle, wid);
                    handle
                })
                .collect()
        }

        fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
            *self.call_poll_count.borrow_mut() += 1;
            calls
                .iter()
                .map(|&(handle, kind)| {
                    if kind == ApiCallKind::Subscribe {
                        if let Some((target, code)) = self.perm_fail_sub_wid
                            && self.handle_to_wid.borrow().get(&handle) == Some(&target)
                        {
                            return ApiCallStatus::Failed(code);
                        }
                        if let Some(target) = self.fail_first_sub_wid
                            && self.handle_to_wid.borrow().get(&handle) == Some(&target)
                            && !*self.failed_once.borrow()
                        {
                            *self.failed_once.borrow_mut() = true;
                            return ApiCallStatus::Failed(20); // k_EResultBusy
                        }
                    }
                    ApiCallStatus::Ok
                })
                .collect()
        }

        fn trigger_downloads(&self, wids: &[u64]) {
            self.dl_batches.borrow_mut().push(wids.to_vec());
            for &wid in wids {
                let about_dir = self.workshop_dir.join(wid.to_string()).join("About");
                let _ = fs::create_dir_all(&about_dir);
                let _ = fs::write(about_dir.join("About.xml"), "<ModMetaData/>");
            }
        }

        fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
            *self.poll_count.borrow_mut() += 1;
            wids.iter()
                .map(|&wid| {
                    let has_about = find_about_xml(&self.workshop_dir.join(wid.to_string())).is_some();
                    ItemPoll {
                        state: if has_about {
                            ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED
                        } else {
                            0
                        },
                        download: None,
                    }
                })
                .collect()
        }
    }

    fn test_spec<'a>(
        removals: &'a [(u64, String)],
        installs: &'a [(u64, String)],
        dir: &'a Path,
        timeout: Duration,
    ) -> SyncBatchSpec<'a> {
        SyncBatchSpec {
            removals,
            installs,
            updates: &[],
            workshop_content_dir: Some(dir),
            uninstall_timeout: timeout,
            install_timeout: timeout,
            update_timeout: timeout,
            estimate: BatchEstimate::default(),
        }
    }

    #[test]
    fn sync_batch_dispatches_removals_and_installs_concurrently_in_windows() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-concurrent-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let ops = MockConcurrentOps::new(dir.clone());

        let removals: Vec<(u64, String)> = (1..=4).map(|i| (i, format!("Rem {i}"))).collect();
        let installs: Vec<(u64, String)> = (101..=104).map(|i| (i, format!("Add {i}"))).collect();

        let mut removed = Vec::new();
        let mut installed = Vec::new();
        let mut flushes = 0usize;

        sync_batch_with_ops(
            &ops,
            &test_spec(&removals, &installs, &dir, Duration::from_secs(10)),
            Duration::ZERO,
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::RemovalDone(wid, res) => {
                    res.unwrap();
                    removed.push(wid);
                }
                SyncBatchEvent::InstallDone(wid, res) => {
                    res.unwrap();
                    installed.push(wid);
                }
                SyncBatchEvent::UpdateDone(_, _) => {}
                SyncBatchEvent::TickFlush => flushes += 1,
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(ops.unsub_batches.borrow().len(), 1);
        assert_eq!(ops.unsub_batches.borrow()[0], vec![1, 2, 3, 4]);
        assert_eq!(ops.sub_batches.borrow().len(), 1);
        assert_eq!(ops.sub_batches.borrow()[0], vec![101, 102, 103, 104]);
        assert_eq!(ops.dl_batches.borrow().len(), 1);
        assert_eq!(ops.dl_batches.borrow()[0], vec![101, 102, 103, 104]);
        assert_eq!(removed.len(), 4);
        assert_eq!(installed.len(), 4);
        assert_eq!(flushes, 1);
    }

    #[test]
    fn sync_batch_fails_fast_when_helper_disconnects() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-broken-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut ops = MockConcurrentOps::new(dir.clone());
        ops.broken_after_calls = Some(0);

        let removals = vec![(1, "Rem 1".into())];
        let installs = vec![(101, "Add 101".into())];
        let mut rem_errs = 0;
        let mut ins_errs = 0;

        sync_batch_with_ops(
            &ops,
            &test_spec(&removals, &installs, &dir, Duration::from_secs(180)),
            Duration::ZERO,
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::RemovalDone(_, Err(_)) => rem_errs += 1,
                SyncBatchEvent::InstallDone(_, Err(_)) => ins_errs += 1,
                _ => {}
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(rem_errs, 1);
        assert_eq!(ins_errs, 1);
    }

    #[test]
    fn sync_batch_retries_throttled_rpc_without_blocking_other_items() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-retry-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut ops = MockConcurrentOps::new(dir.clone());
        ops.fail_first_sub_wid = Some(201);

        let installs = vec![
            (201, "Throttled".into()),
            (202, "Fast A".into()),
            (203, "Fast B".into()),
        ];
        let mut order = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_secs(10)),
            Duration::from_millis(10),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, res) = ev {
                    res.unwrap();
                    order.push(wid);
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(order.len(), 3);
        assert_eq!(order[2], 201, "throttled item retried after others finished");
        assert_eq!(ops.sub_batches.borrow().len(), 2);
        assert_eq!(ops.sub_batches.borrow()[0], vec![201, 202, 203]);
        assert_eq!(ops.sub_batches.borrow()[1], vec![201]);
    }

    #[test]
    fn sync_batch_fails_fast_on_permanent_eresult_and_zero_handle_keeps_utils_enabled() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-permfail-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut ops = MockConcurrentOps::new(dir.clone());
        // 301 gets permanent EResult::FileNotFound (9); 302 gets handle=0; 303..=315 exceed one window.
        ops.perm_fail_sub_wid = Some((301, 9));
        ops.zero_handle_wid = Some(302);

        let installs: Vec<(u64, String)> = (301..=315).map(|i| (i, format!("Mod {i}"))).collect();
        let mut failed_301 = false;
        let mut succeeded = 0usize;

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_secs(180)),
            Duration::ZERO,
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::InstallDone(301, Err(e)) => {
                    assert!(e.to_string().contains("EResult=9"));
                    failed_301 = true;
                }
                SyncBatchEvent::InstallDone(_, Ok(())) => succeeded += 1,
                _ => {}
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert!(failed_301, "permanent EResult=9 should fail fast");
        assert_eq!(succeeded, 14);
        // 301 was never retried or queued for download.
        assert_eq!(ops.sub_batches.borrow().len(), 2);
        assert!(!ops.dl_batches.borrow().iter().flatten().any(|&w| w == 301));
        // Second window still used ISteamUtils (handle=0 on 302 did not disable it).
        assert!(*ops.call_poll_count.borrow() >= 2);
    }

    #[test]
    fn update_watch_waits_for_a_seen_download_to_settle() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let timeout = Duration::from_secs(120);
        let clean = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED;
        let mut w = UpdateWatch::new(t0);
        // Steam still reports the old copy as clean for a moment.
        assert_eq!(w.observe(clean, None, at(100), timeout), UpdateVerdict::Waiting { retrigger: false });
        let busy = clean | ITEM_STATE_NEEDS_UPDATE | ITEM_STATE_DOWNLOADING;
        assert_eq!(w.observe(busy, Some((10, 100)), at(500), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(2000), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(3100), timeout), UpdateVerdict::Done(true));
    }

    #[test]
    fn update_watch_retriggers_once_then_accepts_a_quiet_item() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let timeout = Duration::from_secs(120);
        let clean = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED;
        let mut w = UpdateWatch::new(t0);
        assert_eq!(w.observe(clean, None, at(0), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(4), timeout), UpdateVerdict::Waiting { retrigger: true });
        // Rate-limited sibling not yet retriggered must NOT falsely complete as Done(false) at t=10.
        assert_eq!(w.observe(clean, None, at(10), timeout), UpdateVerdict::Waiting { retrigger: true });
        w.mark_retriggered();
        // Quiet grace starts fresh after retrigger is sent.
        assert_eq!(w.observe(clean, None, at(11), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(18), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(19), timeout), UpdateVerdict::Done(false));
    }

    #[test]
    fn update_watch_resets_stall_and_retrigger_clocks_when_leaving_queue() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let timeout = Duration::from_secs(30);
        let clean = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED;
        let dl = clean | ITEM_STATE_DOWNLOADING;
        let mut w = UpdateWatch::new(t0);
        // Queued behind another active download past timeout & retrigger thresholds.
        assert_eq!(
            w.observe_in_queue(clean, None, at(40), timeout, t0, true),
            UpdateVerdict::Waiting { retrigger: false }
        );
        // Queue becomes idle: must NOT retrigger immediately or mark Done(false).
        assert_eq!(
            w.observe_in_queue(clean, None, at(41), timeout, at(40), false),
            UpdateVerdict::Waiting { retrigger: false }
        );
        assert_eq!(
            w.observe_in_queue(clean, None, at(45), timeout, at(40), false),
            UpdateVerdict::Waiting { retrigger: true }
        );
        // Without calling mark_retriggered(), the flag must not be burned.
        assert_eq!(
            w.observe_in_queue(clean, None, at(46), timeout, at(40), false),
            UpdateVerdict::Waiting { retrigger: true }
        );
        w.mark_retriggered();
        assert_eq!(
            w.observe_in_queue(clean, None, at(46), timeout, at(40), false),
            UpdateVerdict::Waiting { retrigger: false }
        );
        // Transition to active download gets a full fresh timeout window from t=50.
        assert_eq!(
            w.observe_in_queue(dl, None, at(50), timeout, at(40), true),
            UpdateVerdict::Waiting { retrigger: false }
        );
        assert_eq!(
            w.observe_in_queue(dl, None, at(79), timeout, at(40), true),
            UpdateVerdict::Waiting { retrigger: false }
        );
        assert_eq!(
            w.observe_in_queue(dl, None, at(81), timeout, at(40), true),
            UpdateVerdict::Stalled
        );
    }

    #[test]
    fn update_watch_gives_up_without_progress() {
        let t0 = Instant::now();
        let pending = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED | ITEM_STATE_DOWNLOAD_PENDING;
        let mut w = UpdateWatch::new(t0);
        let timeout = Duration::from_secs(60);
        assert!(matches!(w.observe(pending, Some((5, 10)), t0 + Duration::from_secs(30), timeout), UpdateVerdict::Waiting { .. }));
        assert!(matches!(w.observe(pending, Some((5, 10)), t0 + Duration::from_secs(80), timeout), UpdateVerdict::Waiting { .. }));
        assert_eq!(w.observe(pending, Some((5, 10)), t0 + Duration::from_secs(91), timeout), UpdateVerdict::Stalled);
    }

    #[test]
    fn elf_parser_rejects_overflowing_section_headers_without_panicking() {
        let mut buf = vec![0u8; 128];
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 2; // 64-bit
        buf[5] = 1; // little-endian
        buf[40..48].copy_from_slice(&64u64.to_le_bytes()); // e_shoff = 64
        buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize = 64
        buf[60..62].copy_from_slice(&1u16.to_le_bytes()); // e_shnum = 1
        // Section 0: SHT_DYNSYM with overflowing sh_offset / sh_size
        buf[68..72].copy_from_slice(&11u32.to_le_bytes()); // SHT_DYNSYM
        buf[88..96].copy_from_slice(&u64::MAX.to_le_bytes()); // sh_offset
        buf[96..104].copy_from_slice(&1024u64.to_le_bytes()); // sh_size
        buf[104..108].copy_from_slice(&0u32.to_le_bytes()); // sh_link
        buf[120..128].copy_from_slice(&24u64.to_le_bytes()); // sh_entsize
        assert_eq!(parse_elf64_dynsym_for_ugc(&buf), None);
    }

    #[test]
    fn fuzz_elf64_symbol_parser_never_panics() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed
        };
        for i in 0..400 {
            let len = (next() % 256) as usize;
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                *b = (next() >> 56) as u8;
            }
            if i % 2 == 0 && buf.len() >= 6 {
                buf[0..4].copy_from_slice(b"\x7fELF");
                buf[4] = 2;
                buf[5] = 1;
            }
            let _ = parse_elf64_dynsym_for_ugc(&buf);
        }
    }

    /// Models Steam's real serial Workshop downloader: only the active front-of-queue
    /// item reports `ITEM_STATE_DOWNLOADING` and advancing byte counts while queued
    /// siblings wait in `DOWNLOAD_PENDING` with `download: None`.
    struct SerialDownloadOps {
        workshop_dir: PathBuf,
        queue: RefCell<Vec<u64>>,
        progress: RefCell<HashMap<u64, u64>>,
        /// Total steps required per item before its `About.xml` lands on disk.
        steps_needed: HashMap<u64, u64>,
        /// If set, this item stays stuck at byte 10 forever while active.
        stuck_wid: Option<u64>,
        /// Optional item that is an update (already installed on disk).
        update_wids: std::collections::HashSet<u64>,
        /// Track every `trigger_downloads` batch sent.
        dl_batches: RefCell<Vec<Vec<u64>>>,
        next_handle: RefCell<u64>,
        /// When true, queued items report `ITEM_STATE_SUBSCRIBED` (no DOWNLOAD_PENDING)
        /// to exercise retrigger logic while another item is actively downloading.
        drop_pending_flag_when_queued: bool,
        /// Optional time threshold for advancing progress (simulating slow download/validation).
        step_interval: Duration,
        last_step: RefCell<Instant>,
    }

    impl SerialDownloadOps {
        fn new(
            workshop_dir: PathBuf,
            steps_needed: HashMap<u64, u64>,
            step_interval: Duration,
        ) -> Self {
            Self {
                workshop_dir,
                queue: RefCell::new(Vec::new()),
                progress: RefCell::new(HashMap::new()),
                steps_needed,
                stuck_wid: None,
                update_wids: std::collections::HashSet::new(),
                dl_batches: RefCell::new(Vec::new()),
                next_handle: RefCell::new(500),
                drop_pending_flag_when_queued: false,
                step_interval,
                last_step: RefCell::new(Instant::now()),
            }
        }
    }

    impl UgcOps for SerialDownloadOps {
        fn is_broken(&self) -> bool {
            false
        }

        fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            wids.iter()
                .map(|_| {
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    *h
                })
                .collect()
        }

        fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.subscribe_many(wids)
        }

        fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
            vec![ApiCallStatus::Ok; calls.len()]
        }

        fn trigger_downloads(&self, wids: &[u64]) {
            self.dl_batches.borrow_mut().push(wids.to_vec());
            let mut q = self.queue.borrow_mut();
            for &wid in wids {
                if !q.contains(&wid) {
                    q.push(wid);
                }
            }
        }

        fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
            let now = Instant::now();
            // Drop any stuck item from the front of the queue once the caller stopped polling it.
            {
                let mut q = self.queue.borrow_mut();
                while let Some(&front) = q.first() {
                    if !wids.contains(&front) && self.stuck_wid == Some(front) {
                        q.remove(0);
                        *self.last_step.borrow_mut() = now;
                    } else {
                        break;
                    }
                }
            }

            let active = self.queue.borrow().first().copied();
            if let Some(front) = active {
                let mut last = self.last_step.borrow_mut();
                if now.duration_since(*last) >= self.step_interval {
                    *last = now;
                    if self.stuck_wid == Some(front) {
                        self.progress.borrow_mut().entry(front).or_insert(10);
                    } else {
                        let need = self.steps_needed.get(&front).copied().unwrap_or(2);
                        let mut prog = self.progress.borrow_mut();
                        let cur = prog.entry(front).or_insert(0);
                        *cur += 1;
                        if *cur >= need {
                            if !self.update_wids.contains(&front) {
                                let about_dir =
                                    self.workshop_dir.join(front.to_string()).join("About");
                                let _ = fs::create_dir_all(&about_dir);
                                let _ = fs::write(about_dir.join("About.xml"), "<ModMetaData/>");
                            }
                            self.queue.borrow_mut().remove(0);
                        }
                    }
                }
            }

            let q = self.queue.borrow();
            let active_now = q.first().copied();
            let prog = self.progress.borrow();
            wids.iter()
                .map(|&wid| {
                    let is_update = self.update_wids.contains(&wid);
                    if active_now == Some(wid) {
                        let need = self.steps_needed.get(&wid).copied().unwrap_or(2).max(1);
                        let got = prog.get(&wid).copied().unwrap_or(0).min(need);
                        let base = if is_update {
                            ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED | ITEM_STATE_NEEDS_UPDATE
                        } else {
                            ITEM_STATE_SUBSCRIBED
                        };
                        ItemPoll {
                            state: base | ITEM_STATE_DOWNLOADING,
                            download: Some((got * 100, need * 100)),
                        }
                    } else if q.contains(&wid) {
                        let base = if is_update {
                            ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED | ITEM_STATE_NEEDS_UPDATE
                        } else {
                            ITEM_STATE_SUBSCRIBED
                        };
                        let state = if self.drop_pending_flag_when_queued {
                            base
                        } else {
                            base | ITEM_STATE_DOWNLOAD_PENDING
                        };
                        ItemPoll { state, download: None }
                    } else {
                        ItemPoll {
                            state: ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED,
                            download: None,
                        }
                    }
                })
                .collect()
        }
    }

    #[test]
    fn sync_batch_does_not_timeout_queued_installs_while_another_item_progresses() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-serial-queue-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        // Item 101 takes 12 steps * 15ms = 180ms (> 90ms install_timeout) while making steady progress.
        // Queued items 102 and 103 sit in DOWNLOAD_PENDING with 0 bytes until 101 finishes.
        let steps = HashMap::from([(101, 12), (102, 2), (103, 2)]);
        let ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));

        let installs = vec![
            (101, "Slow Mod".into()),
            (102, "Queued Mod A".into()),
            (103, "Queued Mod B".into()),
        ];
        let mut ok_ids = Vec::new();
        let mut failed_ids = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(90)),
            Duration::from_millis(5),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, res) = ev {
                    match res {
                        Ok(()) => ok_ids.push(wid),
                        Err(e) => failed_ids.push((wid, e.to_string())),
                    }
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert!(
            failed_ids.is_empty(),
            "queued installs should not time out while another item is actively progressing: {failed_ids:?}"
        );
        assert_eq!(ok_ids, vec![101, 102, 103]);
    }

    #[test]
    fn sync_batch_stalled_active_download_fails_without_killing_queued_siblings() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-stuck-front-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 10), (102, 2)]);
        let mut ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));
        ops.stuck_wid = Some(101);

        let installs = vec![(101, "Stuck Mod".into()), (102, "Healthy Queued Mod".into())];
        let mut ok_ids = Vec::new();
        let mut failed_ids = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(80)),
            Duration::from_millis(5),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, res) = ev {
                    match res {
                        Ok(()) => ok_ids.push(wid),
                        Err(_) => failed_ids.push(wid),
                    }
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(failed_ids, vec![101], "stuck active download must time out");
        assert_eq!(
            ok_ids,
            vec![102],
            "queued sibling should get a fresh window and succeed after stuck item fails"
        );
    }

    #[test]
    fn sync_batch_all_stalled_items_still_time_out() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-all-stalled-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 100), (102, 100)]);
        // Step interval far larger than timeout -> zero progress anywhere.
        let ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_secs(10));

        let installs = vec![(101, "Stalled A".into()), (102, "Stalled B".into())];
        let mut failed_ids = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(60)),
            Duration::from_millis(5),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, Err(_)) = ev {
                    failed_ids.push(wid);
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        failed_ids.sort();
        assert_eq!(failed_ids, vec![101, 102]);
    }

    #[test]
    fn sync_batch_does_not_preempt_active_download_with_queued_retriggers() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-no-preempt-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 6), (102, 2), (103, 2)]);
        let mut ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));
        // Queued items do not advertise DOWNLOAD_PENDING, which previously caused
        // a retrigger storm of `DownloadItem(..., high_priority=true)` every interval.
        ops.drop_pending_flag_when_queued = true;

        let installs = vec![
            (101, "Active Mod".into()),
            (102, "Queued A".into()),
            (103, "Queued B".into()),
        ];
        let mut ok_ids = Vec::new();

        sync_batch_core(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(200)),
            Duration::from_millis(5),
            Duration::from_millis(20),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, Ok(())) = ev {
                    ok_ids.push(wid);
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(ok_ids, vec![101, 102, 103]);
        // Only the initial subscribe-completion trigger batch should have fired;
        // no high-priority retriggers should have preempted 101 while it was downloading.
        assert_eq!(
            ops.dl_batches.borrow().len(),
            1,
            "unexpected retrigger batches while an item was actively downloading: {:?}",
            *ops.dl_batches.borrow()
        );
    }

    #[test]
    fn sync_batch_does_not_timeout_queued_updates_while_install_progresses() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-queued-update-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 10), (201, 2)]);
        let mut ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));
        ops.update_wids.insert(201);

        let installs = vec![(101, "Slow New Mod".into())];
        let updates = vec![(201, "Queued Update".into())];
        let spec = SyncBatchSpec {
            removals: &[],
            installs: &installs,
            updates: &updates,
            workshop_content_dir: Some(&dir),
            uninstall_timeout: Duration::from_millis(80),
            install_timeout: Duration::from_millis(80),
            update_timeout: Duration::from_millis(80),
            estimate: BatchEstimate::default(),
        };
        let mut install_ok = false;
        let mut update_ok = None;

        sync_batch_core(
            &ops,
            &spec,
            Duration::from_millis(5),
            Duration::from_secs(4),
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::InstallDone(101, Ok(())) => install_ok = true,
                SyncBatchEvent::UpdateDone(201, res) => update_ok = Some(res),
                _ => {}
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert!(install_ok);
        assert!(
            matches!(update_ok, Some(Ok(true))),
            "queued update should succeed after slow install finishes, got: {update_ok:?}"
        );
    }

    fn progress_estimate(download_secs: f32, bytes_per_sec: f32, sizes: HashMap<u64, u64>) -> BatchEstimate {
        BatchEstimate {
            removal_secs: 0.1,
            download_secs,
            bytes_per_sec,
            sizes,
        }
    }

    #[test]
    fn batch_scale_absorbs_size_surprises_without_going_back_or_jumping() {
        let mut scale = BatchScale::new(10.0);
        assert!((scale.step(6.0, 2.0).done - 0.4).abs() < 1e-5);
        // A download turned out 10 s bigger: nothing done is taken back.
        scale.resized();
        let s = scale.step(16.0, 12.0);
        assert!((s.done - 0.4).abs() < 1e-5);
        assert!(s.ceiling > s.done && s.ceiling <= 1.0);
        // Half of what was left since then is half of the rest of the bar.
        assert!((scale.step(8.0, 4.0).done - 0.7).abs() < 1e-5);
        // A download turned out smaller: no jump either.
        scale.resized();
        assert!((scale.step(2.0, 2.0).done - 0.7).abs() < 1e-5);
        // Work that comes back (a retried removal) never pulls the bar back.
        assert!((scale.step(3.0, 3.0).done - 0.7).abs() < 1e-5);
        assert!((scale.step(0.0, 0.0).done - 1.0).abs() < 1e-5);
    }

    /// The mock reports 100 bytes per step, so `steps × 100` is an item's size.
    fn exact_sizes(steps: &HashMap<u64, u64>) -> HashMap<u64, u64> {
        steps.iter().map(|(&w, &n)| (w, n * 100)).collect()
    }

    #[test]
    fn batch_progress_weights_downloads_by_size() {
        let dir = std::env::temp_dir().join(format!("progressionupdt-ugc-weights-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 40), (102, 2)]);
        let ops = SerialDownloadOps::new(dir.clone(), steps.clone(), Duration::from_millis(2));
        let installs = vec![(101, "Big".to_string()), (102, "Small".to_string())];
        let mut spec = test_spec(&[], &installs, &dir, Duration::from_secs(5));
        spec.estimate = progress_estimate(0.05, 1000.0, exact_sizes(&steps));

        let last = RefCell::new(Step::default());
        let seen = RefCell::new(Vec::new());
        let mut done_when_big_finished = None;
        sync_batch_core(
            &ops,
            &spec,
            Duration::from_millis(1),
            Duration::from_secs(4),
            |step, _| {
                *last.borrow_mut() = step;
                seen.borrow_mut().push(step);
            },
            |ev| {
                if let SyncBatchEvent::InstallDone(101, Ok(())) = ev {
                    done_when_big_finished = Some(last.borrow().done);
                }
            },
        );
        let _ = fs::remove_dir_all(&dir);

        // The big mod is ~94% of the work, not half of it.
        let at_big = done_when_big_finished.expect("big mod installed");
        assert!(at_big > 0.8, "big mod finished at {at_big}");
        let seen = seen.into_inner();
        // Exact sizes: the real share done never goes back, and ends at 100%.
        for pair in seen.windows(2) {
            assert!(pair[1].done >= pair[0].done - 1e-5, "went back: {pair:?}");
        }
        assert!((seen.last().unwrap().done - 1.0).abs() < 1e-5);
    }

    /// Tiny deterministic generator for the fuzz tests.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 40) as f32) / ((1u64 << 24) as f32)
        }
        fn below(&mut self, n: usize) -> usize {
            ((self.next() * n as f32) as usize).min(n - 1)
        }
    }

    /// Random batches (sizes, Web API sizes right, far off or missing, odd
    /// speeds): every report stays inside 0..=1 with the ceiling on or above
    /// the work done, the eta is sane, the work done never goes back, there
    /// is always work under way until the batch ends (the bar is never left
    /// with nowhere to go), and it ends at 100%.
    #[test]
    fn fuzz_batch_progress_reports() {
        let mut rng = Lcg(0xba7c4);
        for case in 0..36 {
            let dir = std::env::temp_dir().join(format!("progressionupdt-ugc-fuzz-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let n_installs = 1 + rng.below(5);
            // A few cases carry an update (each waits out Steam's settle time).
            let n_updates = usize::from(case % 9 == 0);
            let mut steps = HashMap::new();
            let installs: Vec<(u64, String)> = (0..n_installs)
                .map(|i| {
                    let wid = 100 + i as u64;
                    steps.insert(wid, 1 + rng.below(25) as u64);
                    (wid, format!("Mod {wid}"))
                })
                .collect();
            let updates: Vec<(u64, String)> = (0..n_updates)
                .map(|i| {
                    let wid = 900 + i as u64;
                    steps.insert(wid, 1 + rng.below(10) as u64);
                    (wid, format!("Update {wid}"))
                })
                .collect();
            let mut ops = SerialDownloadOps::new(dir.clone(), steps.clone(), Duration::from_millis(1));
            ops.update_wids.extend(updates.iter().map(|(w, _)| *w));
            let sizes: HashMap<u64, u64> = exact_sizes(&steps)
                .into_iter()
                .filter_map(|(w, s)| match rng.below(4) {
                    0 => Some((w, s)),
                    1 => Some((w, s * 10)),
                    2 => Some((w, (s / 10).max(1))),
                    _ => None,
                })
                .collect();
            let spec = SyncBatchSpec {
                removals: &[],
                installs: &installs,
                updates: &updates,
                workshop_content_dir: Some(&dir),
                uninstall_timeout: Duration::from_secs(5),
                install_timeout: Duration::from_secs(5),
                update_timeout: Duration::from_secs(5),
                estimate: progress_estimate(0.01 + rng.next() * 2.0, 100.0 + rng.next() * 1e5, sizes),
            };
            let mut seen = Vec::new();
            let mut ok = 0usize;
            sync_batch_core(
                &ops,
                &spec,
                Duration::from_millis(1),
                Duration::from_secs(4),
                |step, _| seen.push(step),
                |ev| match ev {
                    SyncBatchEvent::InstallDone(_, Ok(())) | SyncBatchEvent::UpdateDone(_, Ok(_)) => ok += 1,
                    _ => {}
                },
            );
            let _ = fs::remove_dir_all(&dir);
            assert_eq!(ok, n_installs + n_updates, "case {case}: items failed");
            for s in &seen {
                assert!((0.0..=1.0).contains(&s.done), "case {case}: {s:?}");
                assert!(s.ceiling >= s.done && s.ceiling <= 1.0, "case {case}: {s:?}");
                assert!(s.eta.is_finite() && s.eta >= 0.0, "case {case}: {s:?}");
                if s.done < 1.0 - 1e-5 {
                    assert!(s.ceiling > s.done, "case {case}: nothing under way mid-batch: {s:?}");
                }
            }
            for pair in seen.windows(2) {
                assert!(pair[1].done >= pair[0].done, "case {case}: went back {pair:?}");
            }
            assert!((seen.last().unwrap().done - 1.0).abs() < 1e-5, "case {case}");
        }
    }

    /// A real batch through the shown bar: it never goes back, never sits
    /// still for long while the batch runs, and fills when the batch is done.
    #[test]
    fn shown_bar_keeps_moving_through_a_batch() {
        use crate::model::progress::Progress;
        use crate::ui::state::Meter;

        let dir = std::env::temp_dir().join(format!("progressionupdt-ugc-meter-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let steps: HashMap<u64, u64> = HashMap::from([(101, 30), (102, 4), (103, 60), (104, 10)]);
        let ops = SerialDownloadOps::new(dir.clone(), steps.clone(), Duration::from_millis(4));
        let installs: Vec<(u64, String)> = (101..=104).map(|w| (w, format!("Mod {w}"))).collect();
        let mut spec = test_spec(&[], &installs, &dir, Duration::from_secs(5));
        // 100 bytes every 4 ms, a little time per item: roughly what the mock does.
        spec.estimate = progress_estimate(0.02, 25_000.0, exact_sizes(&steps));

        let start = Instant::now();
        let mut meter = Meter::default();
        meter.restart(&Progress::at(0.0, ""), start);
        let mut trace: Vec<(Instant, f32)> = Vec::new();
        sync_batch_core(
            &ops,
            &spec,
            Duration::from_millis(1),
            Duration::from_secs(4),
            |step, label| {
                let now = Instant::now();
                meter.sample(
                    &Progress {
                        fraction: step.done,
                        ceiling: step.ceiling,
                        eta: step.eta,
                        label,
                    },
                    now,
                );
                trace.push((now, meter.tick(now)));
            },
            |_| {},
        );
        let _ = fs::remove_dir_all(&dir);
        let end = Instant::now();
        let job = end.duration_since(start).as_secs_f32();

        for pair in trace.windows(2) {
            assert!(pair[1].1 >= pair[0].1, "went back");
        }
        // One pixel of the Apply bar's ~318 px track.
        let pixel = 1.0 / 318.0;
        let mut still_since = start;
        let mut last_value = 0.0f32;
        let mut longest_still = 0.0f32;
        for &(at, v) in &trace {
            if v - last_value >= pixel {
                last_value = v;
                still_since = at;
            }
            longest_still = longest_still.max(at.duration_since(still_since).as_secs_f32());
        }
        assert!(
            longest_still < (job * 0.2).max(0.05),
            "sat still for {longest_still:.3}s of a {job:.3}s batch"
        );

        meter.sample(&Progress::at(1.0, "Done!"), end);
        let mut now = end;
        for _ in 0..60 {
            now += Duration::from_millis(16);
            meter.tick(now);
        }
        assert!(meter.is_full());
    }

    /// Steam as it behaves in practice, on a fast clock: RPCs that take a
    /// while, one download at a time at an uneven speed with stalls, an unpack
    /// pause once the bytes are in, queue gaps between items.
    struct SimSteam {
        workshop_dir: PathBuf,
        rng: RefCell<Lcg>,
        sizes: HashMap<u64, u64>,
        speed: f32,
        next_handle: RefCell<u64>,
        calls: RefCell<HashMap<u64, Instant>>,
        unsubscribed: RefCell<HashMap<u64, Instant>>,
        queue: RefCell<Vec<u64>>,
        got: RefCell<HashMap<u64, f32>>,
        unpack_until: RefCell<HashMap<u64, Instant>>,
        installed: RefCell<std::collections::HashSet<u64>>,
        stall_until: RefCell<Instant>,
        gap_until: RefCell<Instant>,
        last_poll: RefCell<Instant>,
    }

    impl SimSteam {
        fn new(workshop_dir: PathBuf, seed: u64, sizes: HashMap<u64, u64>, speed: f32) -> Self {
            let now = Instant::now();
            Self {
                workshop_dir,
                rng: RefCell::new(Lcg(seed)),
                sizes,
                speed,
                next_handle: RefCell::new(1),
                calls: RefCell::new(HashMap::new()),
                unsubscribed: RefCell::new(HashMap::new()),
                queue: RefCell::new(Vec::new()),
                got: RefCell::new(HashMap::new()),
                unpack_until: RefCell::new(HashMap::new()),
                installed: RefCell::new(Default::default()),
                stall_until: RefCell::new(now),
                gap_until: RefCell::new(now),
                last_poll: RefCell::new(now),
            }
        }
        fn rand(&self) -> f32 {
            self.rng.borrow_mut().next()
        }
        fn handles(&self, wids: &[u64]) -> Vec<u64> {
            let now = Instant::now();
            wids.iter()
                .map(|_| {
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    let ready = now + Duration::from_secs_f32(0.05 + self.rand() * 0.4);
                    self.calls.borrow_mut().insert(*h, ready);
                    *h
                })
                .collect()
        }
    }

    impl UgcOps for SimSteam {
        fn is_broken(&self) -> bool {
            false
        }
        fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.handles(wids)
        }
        fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            let now = Instant::now();
            for &w in wids {
                let at = now + Duration::from_secs_f32(0.1 + self.rand() * 0.5);
                self.unsubscribed.borrow_mut().insert(w, at);
            }
            self.handles(wids)
        }
        fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
            let now = Instant::now();
            calls
                .iter()
                .map(|(h, _)| match self.calls.borrow().get(h) {
                    Some(ready) if *ready > now => ApiCallStatus::Pending,
                    _ => ApiCallStatus::Ok,
                })
                .collect()
        }
        fn trigger_downloads(&self, wids: &[u64]) {
            let mut q = self.queue.borrow_mut();
            for &w in wids {
                if !q.contains(&w) && !self.installed.borrow().contains(&w) {
                    q.push(w);
                }
            }
        }
        fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
            let now = Instant::now();
            let dt = now.duration_since(*self.last_poll.borrow()).as_secs_f32();
            *self.last_poll.borrow_mut() = now;
            let front = self.queue.borrow().first().copied();
            if let Some(front) = front
                && now >= *self.gap_until.borrow()
            {
                let size = self.sizes[&front] as f32;
                let unpacking = self.unpack_until.borrow().get(&front).copied();
                match unpacking {
                    Some(until) if now >= until => {
                        let about = self.workshop_dir.join(front.to_string()).join("About");
                        let _ = fs::create_dir_all(&about);
                        let _ = fs::write(about.join("About.xml"), "<ModMetaData/>");
                        self.installed.borrow_mut().insert(front);
                        self.queue.borrow_mut().remove(0);
                        *self.gap_until.borrow_mut() = now + Duration::from_secs_f32(self.rand() * 0.3);
                    }
                    Some(_) => {}
                    None => {
                        if now >= *self.stall_until.borrow() {
                            if self.rand() < 0.02 {
                                *self.stall_until.borrow_mut() = now + Duration::from_secs_f32(0.3 + self.rand() * 1.2);
                            } else {
                                let speed = self.speed * (0.3 + self.rand() * 1.4);
                                let mut got = self.got.borrow_mut();
                                let g = got.entry(front).or_insert(0.0);
                                *g = (*g + speed * dt).min(size);
                                if *g >= size {
                                    let unpack = 0.05 + size / self.speed * 0.15 * self.rand();
                                    self.unpack_until.borrow_mut().insert(front, now + Duration::from_secs_f32(unpack));
                                }
                            }
                        }
                    }
                }
            }
            let q = self.queue.borrow();
            let got = self.got.borrow();
            wids.iter()
                .map(|w| {
                    if let Some(at) = self.unsubscribed.borrow().get(w) {
                        let state = if now >= *at { 0 } else { ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED };
                        return ItemPoll { state, download: None };
                    }
                    if self.installed.borrow().contains(w) {
                        return ItemPoll { state: ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED, download: None };
                    }
                    if q.first() == Some(w) && now >= *self.gap_until.borrow() {
                        let size = self.sizes[w];
                        let g = got.get(w).copied().unwrap_or(0.0) as u64;
                        return ItemPoll {
                            state: ITEM_STATE_SUBSCRIBED | ITEM_STATE_DOWNLOADING,
                            download: Some((g, size)),
                        };
                    }
                    if q.contains(w) {
                        return ItemPoll { state: ITEM_STATE_SUBSCRIBED | ITEM_STATE_DOWNLOAD_PENDING, download: None };
                    }
                    ItemPoll { state: ITEM_STATE_SUBSCRIBED, download: None }
                })
                .collect()
        }
    }

    /// Whole simulated Apply jobs (stages with mis-estimated durations, a
    /// batch on `SimSteam`, sizes the Web API got wrong) shown through the
    /// meter at 60 fps. Writes one CSV per job (seconds, real, ceiling, shown)
    /// to `$PU_SIM_OUT` for plotting, and checks the shown bar never sits
    /// still for long. Slow, so it runs on request:
    /// `PU_SIM_OUT=/tmp/sim cargo test simulate_apply_jobs -- --ignored`.
    #[test]
    #[ignore]
    fn simulate_apply_jobs() {
        use crate::model::progress::{
            BATCH, Progress, STEAM_OPEN, SYNC_FINISH, SYNC_PREPARE, Timings, Tracker,
        };
        use crate::ui::state::Meter;
        let out = std::env::var("PU_SIM_OUT").ok().map(PathBuf::from);
        let mut rng = Lcg(0x51a1);
        for job in 0..8 {
            let dir = std::env::temp_dir().join(format!("progressionupdt-sim-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let (n_installs, n_removals) = (2 + rng.below(9), rng.below(12));
            let mut sizes = HashMap::new();
            let installs: Vec<(u64, String)> = (0..n_installs)
                .map(|i| {
                    let wid = 1000 + i as u64;
                    let mb = if rng.next() < 0.15 { 40.0 + rng.next() * 160.0 } else { 0.1 + rng.next() * 12.0 };
                    sizes.insert(wid, (mb * 1024.0 * 1024.0) as u64);
                    (wid, format!("Mod {wid}"))
                })
                .collect();
            let removals: Vec<(u64, String)> =
                (0..n_removals).map(|i| (5000 + i as u64, format!("Old {i}"))).collect();
            let hints: HashMap<u64, u64> = sizes
                .iter()
                .filter_map(|(&w, &s)| match rng.below(5) {
                    0 => None,
                    1 => Some((w, s * 4)),
                    2 => Some((w, s / 4)),
                    _ => Some((w, s)),
                })
                .collect();
            let speed = (25.0 + rng.next() * 60.0) * 1024.0 * 1024.0;
            let ops = SimSteam::new(dir.clone(), 7 + job, sizes, speed);
            let timings = Timings::default();
            let mut estimate = BatchEstimate::from_timings(&timings, hints);
            estimate.bytes_per_sec = speed * (0.4 + rng.next() * 1.5);
            estimate.download_secs = 0.3 + rng.next() * 0.6;
            estimate.removal_secs = 0.05 + rng.next() * 0.3;
            let open_secs = if rng.next() < 0.3 { 2.5 + rng.next() * 3.0 } else { 0.3 + rng.next() };

            let (tx, rx) = std::sync::mpsc::channel::<Option<Progress>>();
            let display = std::thread::spawn(move || {
                let start = Instant::now();
                let mut meter = Meter::default();
                meter.restart(&Progress::at(0.0, ""), start);
                let mut last = Progress::at(0.0, "");
                let mut rows = Vec::new();
                let mut done_at = None;
                loop {
                    let now = Instant::now();
                    loop {
                        match rx.try_recv() {
                            Ok(Some(p)) => {
                                meter.sample(&p, now);
                                last = p;
                            }
                            Ok(None) => {
                                done_at.get_or_insert(now);
                            }
                            Err(_) => break,
                        }
                    }
                    let shown = meter.tick(now);
                    rows.push((now.duration_since(start).as_secs_f32(), last.fraction, last.ceiling, shown));
                    if done_at.is_some_and(|d| now.duration_since(d) > Duration::from_millis(500)) {
                        return rows;
                    }
                    std::thread::sleep(Duration::from_millis(16));
                }
            });

            let sink = tx.clone();
            let mut tracker =
                Tracker::new(&timings, &[SYNC_PREPARE, STEAM_OPEN, BATCH, SYNC_FINISH], move |p| {
                    let _ = sink.send(Some(p));
                });
            let wids: Vec<u64> = installs.iter().map(|(w, _)| *w).collect();
            tracker.set_secs(BATCH, estimate.batch_secs(removals.len(), &wids, &[]));
            tracker.enter(SYNC_PREPARE, "Reading");
            std::thread::sleep(Duration::from_secs_f32(0.1 + rng.next() * 0.3));
            tracker.enter_keep_label(STEAM_OPEN);
            std::thread::sleep(Duration::from_secs_f32(open_secs));
            let spec = SyncBatchSpec {
                removals: &removals,
                installs: &installs,
                updates: &[],
                workshop_content_dir: Some(&dir),
                uninstall_timeout: Duration::from_secs(20),
                install_timeout: Duration::from_secs(20),
                update_timeout: Duration::from_secs(20),
                estimate,
            };
            tracker.enter_keep_label(BATCH);
            sync_batch_core(&ops, &spec, DEFAULT_POLL_INTERVAL, Duration::from_secs(4), |step, label| {
                tracker.step(step, label)
            }, |_| {});
            tracker.enter(SYNC_FINISH, "Flushing");
            std::thread::sleep(Duration::from_secs_f32(0.2 + rng.next() * 0.8));
            tracker.complete("Done!");
            let _ = tx.send(None);
            let rows = display.join().unwrap();
            let _ = fs::remove_dir_all(&dir);

            if let Some(out) = &out {
                fs::create_dir_all(out).unwrap();
                let mut csv = String::from("t,real,ceiling,shown\n");
                for (t, r, c, v) in &rows {
                    csv.push_str(&format!("{t:.3},{r:.5},{c:.5},{v:.5}\n"));
                }
                fs::write(out.join(format!("job{job}.csv")), csv).unwrap();
            }
            // Before "Done!", never more than a second without a visible pixel of motion.
            let end = rows.iter().find(|r| r.1 >= 1.0).map_or(f32::MAX, |r| r.0);
            let mut still_since = 0.0;
            let mut last_v = 0.0;
            for &(t, _, _, v) in rows.iter().filter(|r| r.0 < end) {
                if v - last_v >= 1.0 / 318.0 {
                    last_v = v;
                    still_since = t;
                }
                assert!(t - still_since < 1.0, "job {job}: still from {still_since:.2}s to {t:.2}s");
            }
            assert!(rows.last().unwrap().3 >= 1.0, "job {job} never filled");
        }
    }
