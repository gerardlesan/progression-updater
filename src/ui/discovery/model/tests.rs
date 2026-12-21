    use super::*;

    fn sample_candidates(n: usize) -> Vec<DiscoveryCandidate> {
        (0..n)
            .map(|i| {
                DiscoveryCandidate::new(
                    format!("ws:{}", 1000 + i),
                    format!("Curious Mod {i}"),
                    "Author".into(),
                    Some(PathBuf::from(format!("/tmp/m{i}.png"))),
                )
            })
            .collect()
    }

    fn state(w: f32, h: f32, n: usize) -> DiscoveryState {
        let mut st = DiscoveryState::new_with_seed(42);
        st.set_viewport(w, h, 0.0);
        st.set_candidates(sample_candidates(n), 0.0);
        st
    }

    fn run(st: &mut DiscoveryState, from: f64, to: f64) {
        let mut t = from;
        while t < to {
            t += 1.0 / 120.0;
            st.advance(t);
        }
    }

    fn travel(st: &DiscoveryState, r: usize) -> f64 {
        st.rows[r].travel(st.metrics.unwrap().stride)
    }

    /// A card of row `r` sitting near the middle of the canvas.
    fn middle_tile(st: &DiscoveryState, r: usize) -> u64 {
        let m = st.metrics.unwrap();
        st.rows[r]
            .tiles
            .iter()
            .min_by(|a, b| {
                let da = (st.tile_x(&m, r, a) + m.card_w / 2.0 - m.canvas_w / 2.0).abs();
                let db = (st.tile_x(&m, r, b) + m.card_w / 2.0 - m.canvas_w / 2.0).abs();
                da.total_cmp(&db)
            })
            .unwrap()
            .id
    }

    #[test]
    fn metrics_are_whole_pixels_and_adapt_rows() {
        for (w, h, rows) in [
            (3200.0, 1800.0, 4),
            (1540.0, 880.0, 4),
            (920.0, 560.0, 3),
            (680.0, 400.0, 2),
            (500.0, 260.0, 1),
            (1280.0, 560.0, 3),
        ] {
            let m = CarouselMetrics::compute(w, h);
            assert_eq!(m.rows, rows, "{w}x{h}");
            for v in [m.card_w, m.card_h, m.gap_x, m.stride, m.side, m.top, m.fade_w] {
                assert_eq!(v, v.round(), "{w}x{h}: {v} is fractional");
            }
            for r in 0..m.rows {
                assert_eq!(m.row_x0(r), m.row_x0(r).round());
                let mid = m.row_top(r) + m.card_h / 2.0;
                assert_eq!(m.row_at(mid), Some(r));
            }
            let total_h = m.rows as f32 * (m.card_h + m.gap_y) - m.gap_y;
            assert!(total_h <= m.canvas_h, "{w}x{h}: rows overflow");
        }
    }

    #[test]
    fn rows_keep_moving_in_alternating_directions() {
        let mut st = state(1400.0, 760.0, 300);
        let stride = f64::from(st.metrics.unwrap().stride);
        let start: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        let mut still = vec![0usize; st.rows.len()];
        let mut prev = start.clone();
        let mut samples = 0;
        let mut t = 1.0;
        run(&mut st, 0.0, t);
        while t < 15.0 {
            t += 1.0 / 120.0;
            st.advance(t);
            samples += 1;
            for r in 0..st.rows.len() {
                let now = travel(&st, r);
                if (now - prev[r]).abs() < 1e-3 {
                    still[r] += 1;
                }
                prev[r] = now;
            }
        }
        for r in 0..st.rows.len() {
            let moved = travel(&st, r) - start[r];
            let dir = if r % 2 == 0 { 1.0 } else { -1.0 };
            assert!(moved * dir > stride * 3.0, "row {r} moved {moved}");
            let idle = still[r] as f64 / samples as f64;
            assert!(idle < 0.55, "row {r} stood still {:.0}% of the time", idle * 100.0);
        }
        // Rows keep their own rhythm instead of stepping in lockstep.
        let ends: Vec<Option<f64>> = st.rows.iter().map(|r| r.seg.map(|s| s.end())).collect();
        assert!(ends.windows(2).any(|w| w[0] != w[1]), "{ends:?}");
    }

    #[test]
    fn hovering_a_card_stops_only_its_row() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 2.0);
        let tile = middle_tile(&st, 1);
        st.hover(Some(tile), 2.0);
        let settled_t = 2.0 + STOP_MAX_S + 0.05;
        run(&mut st, 2.0, settled_t);
        let held = travel(&st, 1);
        let others: Vec<f64> = [0, 2, 3].iter().map(|&r| travel(&st, r)).collect();
        run(&mut st, settled_t, 8.0);
        assert_eq!(travel(&st, 1), held, "the hovered row must hold still");
        for (i, &r) in [0, 2, 3].iter().enumerate() {
            assert!((travel(&st, r) - others[i]).abs() > 100.0, "row {r} stopped too");
        }
        assert!(st.find_tile(tile).is_some(), "the hovered card stays");
        assert!(st.take_events().iter().any(|e| matches!(e, DiscoveryEvent::Preview(_))));

        // Leaving the card into empty space unfocuses it and resumes the row
        // after the grace period (empty space behaves like no card).
        st.hover(None, 8.0);
        assert_eq!(st.active_focus_tile_id(), None);
        run(&mut st, 8.0, 8.0 + RESUME_S - 0.05);
        assert_eq!(travel(&st, 1), held, "resumed before the grace period");
        run(&mut st, 8.0 + RESUME_S - 0.05, 10.5);
        assert!(travel(&st, 1) < held, "row 1 moves left again");
    }

    #[test]
    fn selection_stops_every_row_and_draws_no_frames() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.5);
        let tile = middle_tile(&st, 2);
        assert!(matches!(st.handle_click(Some(tile)), ClickOutcome::Selected(_)));
        run(&mut st, 1.5, 3.0);
        let held: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        run(&mut st, 3.0, 20.0);
        for (r, h) in held.iter().enumerate() {
            assert_eq!(travel(&st, r), *h, "row {r} moved while a card was selected");
        }
        assert!(st.dim.value > 0.99);
        assert!(!st.needs_frames(20.0));
        assert_eq!(st.next_deadline(), None);

        assert_eq!(st.handle_click(None), ClickOutcome::Unselected);
        run(&mut st, 20.0, 22.0);
        assert!((0..st.rows.len()).all(|r| travel(&st, r) != held[r]));
    }

    #[test]
    fn suspension_stops_every_row() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.5);
        st.suspended = true;
        run(&mut st, 1.5, 2.0);
        assert!(!st.needs_frames(2.0) || st.rows.iter().all(|r| !r.is_moving()));
        let held: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        run(&mut st, 2.0, 10.0);
        assert!((0..st.rows.len()).all(|r| travel(&st, r) == held[r]));
        assert!(!st.needs_frames(10.0));
    }

    #[test]
    fn no_duplicate_mods_on_screen() {
        let mut st = state(1540.0, 880.0, 400);
        let mut rects = Vec::new();
        let mut t = 0.0;
        for _ in 0..60 {
            run(&mut st, t, t + 0.5);
            t += 0.5;
            let mut seen = HashSet::new();
            for tile in st.rows.iter().flat_map(|r| r.tiles.iter()) {
                assert!(seen.insert(tile.cand), "duplicate mod in the rows");
            }
            st.visible_tiles(&mut rects);
            let m = st.metrics.unwrap();
            // The canvas stays covered edge to edge in every row.
            for r in 0..m.rows {
                let y = m.row_top(r) + 1.0;
                for x in [1.0, m.canvas_w / 2.0, m.canvas_w - 2.0] {
                    let covered = rects.iter().any(|rc| {
                        rc.y <= y && y < rc.y + rc.h && rc.x <= x && x < rc.x + rc.w + m.gap_x
                    });
                    assert!(covered, "row {r} has a hole at x={x}");
                }
            }
        }
    }

    #[test]
    fn preview_follows_the_lifted_card() {
        let mut st = state(1200.0, 620.0, 120);
        let _ = st.take_events();
        let a = middle_tile(&st, 0);
        let b = middle_tile(&st, 1);
        let key = |st: &DiscoveryState, id| {
            let (_, t) = st.find_tile(id).unwrap();
            DiscoveryEvent::Preview(st.candidates[t.cand].preview_key.clone())
        };

        // Passing from card A into the gap unfocuses A cleanly before entering B.
        st.hover(Some(a), 0.1);
        run(&mut st, 0.1, 0.35);
        assert_eq!(st.active_focus_tile_id(), Some(a));
        assert_eq!(st.take_events(), vec![key(&st, a)]);

        st.hover(None, 0.35);
        assert_eq!(st.active_focus_tile_id(), None);
        run(&mut st, 0.35, 0.6);
        let (_, tile_a) = st.find_tile(a).unwrap();
        assert_eq!(tile_a.focus.value, 0.0, "card A should unfocus in the gap");

        // Unselecting by clicking another card hands it the focus and preview.
        st.handle_click(Some(a));
        let _ = st.take_events();
        st.hover(Some(b), 0.7);
        assert_eq!(st.handle_click(Some(b)), ClickOutcome::Unselected);
        run(&mut st, 0.7, 1.0);
        assert_eq!(st.active_focus_tile_id(), Some(b));
        assert_eq!(st.take_events(), vec![key(&st, b)]);
    }

    #[test]
    fn spotlight_rotates_and_previews() {
        let mut st = state(1400.0, 760.0, 300);
        let first = st.spotlight;
        assert!(first.is_some());
        assert_eq!(st.take_events().len(), 1);
        run(&mut st, 0.0, SPOTLIGHT_S * 3.0);
        assert_ne!(st.spotlight, first);
        assert!(st.take_events().len() >= 3);
    }

    #[test]
    fn two_click_switching() {
        let mut st = state(1200.0, 620.0, 120);
        let a = middle_tile(&st, 0);
        let b = middle_tile(&st, 1);
        assert!(matches!(st.handle_click(Some(a)), ClickOutcome::Selected(_)));
        assert_eq!(st.handle_click(Some(b)), ClickOutcome::Unselected);
        assert_eq!(st.selected, None);
        assert!(matches!(st.handle_click(Some(b)), ClickOutcome::Selected(_)));
        assert_eq!(st.selected, Some(b));
    }

    #[test]
    fn drag_scrubs_single_row_then_throw_coasts_to_a_card() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.2);
        let stride = f64::from(st.metrics.unwrap().stride);
        let dragged_row = 1;
        let pressed = middle_tile(&st, dragged_row);

        // Empty space between cards cannot be dragged or clicked to select.
        st.pointer_down(900.0, None, 1.2);
        assert!(!st.pointer_move(820.0, 1.25));
        assert_eq!(st.pointer_up(1.25), ClickOutcome::Noop);

        // Pressing a card drags only its row.
        st.pointer_down(900.0, Some(pressed), 1.25);
        assert!(!st.pointer_move(903.0, 1.26), "below the drag threshold");
        assert!(st.pointer_move(890.0, 1.27));
        let base: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        assert!(st.pointer_move(890.0 - 500.0, 1.4));
        assert!(
            (travel(&st, dragged_row) - base[dragged_row] + 500.0).abs() < 1e-2,
            "dragged row not scrubbed"
        );
        for (r, b) in base.iter().enumerate() {
            if r != dragged_row {
                assert!(
                    (travel(&st, r) - b).abs() < 1e-2,
                    "undragged row {r} should not move during pointer_move"
                );
            }
        }
        st.pointer_move(890.0 - 560.0, 1.42);
        assert_eq!(st.pointer_up(1.42), ClickOutcome::Noop);
        assert!(st.rows[dragged_row].is_moving());
        let at_release = travel(&st, dragged_row);

        // The dragged row coasts on leftwards and lands on a card boundary.
        let mut t = 1.42;
        let mut landed_at = None;
        while landed_at.is_none() && t < 3.0 {
            t += 1.0 / 120.0;
            st.advance(t);
            if !st.rows[dragged_row].is_moving() {
                landed_at = Some(travel(&st, dragged_row));
            }
        }
        let now = landed_at.expect("dragged row never landed");
        assert!(now < at_release - 50.0, "dragged row did not coast with the throw");
        let off = now.rem_euclid(stride);
        assert!(off < 0.5 || stride - off < 0.5, "dragged row landed between cards");

        // Then every row carries on in its own direction.
        let landed: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        run(&mut st, t, t + 4.0);
        for (r, l) in landed.iter().enumerate() {
            let dir = if r % 2 == 0 { 1.0 } else { -1.0 };
            assert!((travel(&st, r) - l) * dir > stride, "row {r} did not resume");
        }
    }

    #[test]
    fn cards_grow_symmetrically_by_whole_pixels() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.7);
        let id = middle_tile(&st, 0);
        st.handle_click(Some(id));
        run(&mut st, 1.7, 3.0);
        let mut rects = Vec::new();
        st.visible_tiles(&mut rects);
        let sel = rects.last().unwrap();
        assert!(sel.selected);
        let m = st.metrics.unwrap();
        let (r, tile) = st.find_tile(id).unwrap();
        let base_x = st.tile_x(&m, r, tile);
        assert_eq!(base_x - sel.x, (sel.w - m.card_w) / 2.0);
        assert!(sel.w > m.card_w);
        for r in &rects {
            assert_eq!(r.x, r.x.round());
            assert_eq!(r.w, r.w.round());
        }
    }

    #[test]
    fn focus_and_select_expand_without_late_tail_jump() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.0);
        let id = middle_tile(&st, 0);
        st.hover(Some(id), 1.0);

        let mut rects = Vec::new();
        let mut widths = Vec::new();
        let mut t = 1.0;
        for _ in 0..24 {
            t += 1.0 / 60.0;
            st.advance(t);
            st.visible_tiles(&mut rects);
            let w = rects.iter().find(|r| r.id == id).unwrap().w;
            widths.push(w);
        }
        // Once the card stops growing on 60fps ticks, it must never jump again.
        let mut stopped = false;
        for pair in widths.windows(2) {
            assert!(pair[1] >= pair[0], "hover width should be monotonic");
            if pair[1] == pair[0] {
                stopped = true;
            } else {
                assert!(
                    !stopped,
                    "late rounding jump detected after plateau: {widths:?}"
                );
            }
        }
    }

    #[test]
    fn reduced_motion_jumps_and_sleeps_between_steps() {
        let mut st = state(1400.0, 760.0, 300);
        st.motion_scale = 0.0;
        run(&mut st, 0.0, 2.0);
        assert!(st.rows.iter().all(|r| !r.is_moving()));
        let deadline = st.next_deadline().unwrap();
        assert!(deadline > 2.0);
        for r in 0..st.rows.len() {
            let s = f64::from(st.rows[r].scroll);
            let stride = f64::from(st.metrics.unwrap().stride);
            let off = s.rem_euclid(stride);
            assert!(off < 0.5 || stride - off < 0.5);
        }
    }

    #[test]
    fn resize_keeps_cards_and_covers_the_new_width() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.0);
        let ids: HashSet<u64> = st.rows[0].tiles.iter().map(|t| t.id).collect();
        st.set_viewport(1420.0, 760.0, 1.0);
        let still = st.rows[0].tiles.iter().filter(|t| ids.contains(&t.id)).count();
        assert!(still >= ids.len() - 2);
        st.set_viewport(2000.0, 760.0, 1.0);
        run(&mut st, 1.0, 1.1);
        let mut rects = Vec::new();
        st.visible_tiles(&mut rects);
        let m = st.metrics.unwrap();
        assert!(rects.iter().any(|r| r.x + r.w >= m.canvas_w - m.stride));
    }

    #[test]
    fn bezier_is_monotonic_and_pinned() {
        let mut prev = 0.0;
        for i in 0..=100 {
            let v = STEP_CURVE.ease(i as f32 / 100.0);
            assert!(v + 1e-4 >= prev, "not monotonic at {i}");
            prev = v;
        }
        assert_eq!(STEP_CURVE.ease(0.0), 0.0);
        assert_eq!(STEP_CURVE.ease(1.0), 1.0);
    }
