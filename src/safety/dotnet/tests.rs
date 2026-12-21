    use super::*;

    #[test]
    fn rejects_non_pe_bytes_without_panicking() {
        let res = inspect_dll_bytes(b"not a dll at all");
        assert!(res.unreadable);
    }

    #[test]
    fn cil_scanner_detects_call_token_and_ignores_immediate_integers() {
        let mut targets = HashSet::new();
        targets.insert(0x0000_0042);

        // ldc.i4 0x0A000042 (opcode 0x20 + 4-byte immediate) -> must NOT trigger!
        // ret (0x2A)
        let safe_il = [0x20, 0x42, 0x00, 0x00, 0x0A, 0x2A];
        assert!(!il_calls_any_member_ref(&safe_il, &targets));

        // nop (0x00), call 0x0A000042 (0x28 + token), ret (0x2A) -> MUST trigger!
        let call_il = [0x00, 0x28, 0x42, 0x00, 0x00, 0x0A, 0x2A];
        assert!(il_calls_any_member_ref(&call_il, &targets));
    }

    /// Flips random bytes of real assemblies and requires the reader never to
    /// panic or hang on them.
    #[test]
    #[ignore = "mutates local DLLs: PU_DLLS=a.dll,b.dll cargo test --release mutated_real -- --ignored"]
    fn mutated_real_assemblies_never_panic() {
        let paths = std::env::var("PU_DLLS").unwrap();
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for path in paths.split(',') {
            let original = fs::read(path).unwrap();
            for round in 0..400 {
                let mut bytes = original.clone();
                for _ in 0..(1 + round % 16) {
                    let at = (next() % bytes.len() as u64) as usize;
                    bytes[at] = next() as u8;
                }
                if round % 50 == 0 {
                    bytes.truncate((next() % bytes.len() as u64) as usize);
                }
                let _ = inspect_dll_bytes(&bytes);
                let tmp = std::env::temp_dir().join(format!("pu-fuzz-{}.dll", std::process::id()));
                fs::write(&tmp, &bytes).unwrap();
                let _ = read_assembly_header(&tmp);
                let _ = fs::remove_file(&tmp);
            }
        }
    }

