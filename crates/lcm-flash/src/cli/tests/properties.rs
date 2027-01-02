use super::*;
use proptest::prelude::*;

fn token_strategy() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9._:/-]{1,20}".prop_filter("must not start with dash", |s| !s.starts_with('-'))
}

fn probe_selector_strategy() -> impl Strategy<Value = String> {
    (0u16..=u16::MAX, 0u16..=u16::MAX, "[A-F0-9]{1,16}")
        .prop_map(|(vid, pid, serial)| format!("{vid:04x}:{pid:04x}:{serial}"))
}

proptest! {
    #[test]
    fn image_tag_maps_v0_0_2_and_numeric_versions(id in 1u32..=u32::MAX) {
        let version = ImageVersion::try_new(id).unwrap();
        let expected = if id == 2 {
            "v0.0.2".to_owned()
        } else {
            format!("v{id}")
        };
        let tag = build::image_tag(version);
        prop_assert_eq!(tag.as_ref(), expected);
    }

    #[test]
    fn select_single_probe_matches_cardinality_model(
        probes in proptest::collection::vec(token_strategy(), 0..=6),
    ) {
        match probes.as_slice() {
            [] => prop_assert!(select_single_probe(&probes).is_err()),
            [only] => prop_assert_eq!(select_single_probe(&probes).unwrap(), only.clone()),
            many => {
                let err = select_single_probe(&probes).unwrap_err().to_string();
                prop_assert!(err.contains(&many.len().to_string()));
                for probe in many {
                    prop_assert!(err.contains(probe));
                }
            }
        }
    }

    #[test]
    fn cli_build_and_update_versions_roundtrip(
        version in 1u32..=u32::MAX,
        app in token_strategy(),
        loader in token_strategy(),
        output in token_strategy(),
        port in token_strategy(),
    ) {
        let v = version.to_string();
        let version = ImageVersion::try_new(version).unwrap();

        let cli = Cli::try_parse_from([
            "lcm-flash", "build", "--version", &v, "--app", &app, "--output", &output,
        ]).unwrap();
        prop_assert_eq!(
            cli.command,
            Command::Build(build::BuildArgs {
                version,
                app: Some(PathBuf::from(&app)),
                output: Some(PathBuf::from(&output)),
            })
        );

        let cli = Cli::try_parse_from([
            "lcm-flash", "update", "bundle", "shim.bin", &loader, &v, &app, &output,
        ]).unwrap();
        prop_assert_eq!(
            cli.command,
            Command::Update(update::UpdateArgs {
                command: update::UpdateCommand::Bundle {
                    shim: PathBuf::from("shim.bin"),
                    bootloader: PathBuf::from(&loader),
                    version,
                    app: PathBuf::from(&app),
                    output: PathBuf::from(&output),
                },
            })
        );

        let cli = Cli::try_parse_from([
            "lcm-flash", "update", "uart", &v, &app, &port,
        ]).unwrap();
        prop_assert_eq!(
            cli.command,
            Command::Update(update::UpdateArgs {
                command: update::UpdateCommand::Uart {
                    version,
                    app: PathBuf::from(&app),
                    port,
                },
            })
        );
    }

    #[test]
    fn cli_audit_flags_roundtrip(image in token_strategy(), app in any::<bool>()) {
        let mut argv = vec!["lcm-flash", "audit"];
        if app {
            argv.push("--app");
        }
        argv.push(&image);
        let cli = Cli::try_parse_from(argv).unwrap();
        prop_assert_eq!(
            cli.command,
            Command::Audit(AuditArgs {
                image: PathBuf::from(image),
                app,
            })
        );
    }

}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    #[test]
    fn cli_flash_authorization_matrix_enforces_conflicts_and_requirements(
        probe in probe_selector_strategy(),
        current in token_strategy(),
        image in token_strategy(),
    ) {
        for dry_run in [false, true] {
            for has_probe in [false, true] {
                for has_current in [false, true] {
                    for recover in [false, true] {
                        for confirmed in [false, true] {
                            let mut argv: Vec<&str> = vec!["lcm-flash", "flash"];
                            if dry_run {
                                argv.push("--dry-run");
                            }
                            if has_probe {
                                argv.extend(["--probe", &probe]);
                            }
                            if has_current {
                                argv.extend(["--current", &current]);
                            }
                            if recover {
                                argv.push("--recover");
                            }
                            if confirmed {
                                argv.push("--write");
                            }
                            argv.push(&image);

                            let expected_ok = if dry_run {
                                !has_probe && !has_current && !recover && !confirmed
                            } else {
                                has_probe && confirmed && (has_current != recover)
                            };
                            let parsed = Cli::try_parse_from(&argv);
                            prop_assert_eq!(
                                parsed.is_ok(),
                                expected_ok,
                                "argv={:?} expected_ok={}",
                                argv,
                                expected_ok
                            );
                            if let Ok(cli) = parsed {
                                prop_assert_eq!(
                                    cli.command,
                                    Command::Flash(FlashArgs {
                                        dry_run,
                                        probe: has_probe.then(|| probe.clone()),
                                        current: has_current.then(|| PathBuf::from(&current)),
                                        recover,
                                        confirmed,
                                        image: PathBuf::from(&image),
                                    })
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cli_probe_restore_authorization_matrix(
        probe in probe_selector_strategy(),
        current in token_strategy(),
        sha256 in "[0-9a-fA-F]{8,64}",
        backup in token_strategy(),
    ) {
        for has_probe in [false, true] {
            for has_current in [false, true] {
                for recover in [false, true] {
                    for confirmed in [false, true] {
                        let mut argv: Vec<&str> = vec!["lcm-flash", "probe", "restore"];
                        if has_probe {
                            argv.extend(["--probe", &probe]);
                        }
                        if has_current {
                            argv.extend(["--current", &current]);
                        }
                        if recover {
                            argv.push("--recover");
                        }
                        if confirmed {
                            argv.push("--write");
                        }
                        argv.extend(["--sha256", &sha256, &backup]);

                        let expected_ok = has_probe && confirmed && (has_current != recover);
                        let parsed = Cli::try_parse_from(&argv);
                        prop_assert_eq!(
                            parsed.is_ok(),
                            expected_ok,
                            "argv={:?} expected_ok={}",
                            argv,
                            expected_ok
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn cli_update_ble_flags_roundtrip(
        no_reboot in any::<bool>(),
        use_usb in any::<bool>(),
        version in 1u32..=u32::MAX,
        app in token_strategy(),
        device_name in "[a-zA-Z0-9 _-]{1,16}".prop_filter("non-flag", |s| !s.starts_with('-')),
    ) {
        let v = version.to_string();
        let mut argv: Vec<&str> = vec!["lcm-flash", "update", "ble"];
        if no_reboot {
            argv.push("--no-reboot");
        }
        if use_usb {
            argv.push("--usb");
        } else {
            argv.extend(["--device", &device_name]);
        }
        argv.extend([v.as_str(), app.as_str()]);
        let cli = Cli::try_parse_from(&argv).unwrap();
        let Command::Update(update::UpdateArgs {
            command: update::UpdateCommand::Ble(ble_args),
        }) = cli.command
        else {
            return Err(TestCaseError::fail("expected update ble"));
        };
        prop_assert_eq!(ble_args.no_reboot, no_reboot);
        prop_assert_eq!(ble_args.version.get(), version);
        prop_assert_eq!(ble_args.app, PathBuf::from(app));
    }
}
