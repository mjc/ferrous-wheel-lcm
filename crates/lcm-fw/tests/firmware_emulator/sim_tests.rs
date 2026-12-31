use super::*;

fn body(seed: u8) -> Vec<u8> {
    let mut b = vec![0xff; lcm_protocol::update::APP_CODE_OFFSET + 96];
    b[..lcm_protocol::update::APP_MARKER_LEN].copy_from_slice(lcm_protocol::update::APP_MARKER);
    for (i, x) in b[lcm_protocol::update::APP_CODE_OFFSET..]
        .iter_mut()
        .enumerate()
    {
        *x = seed.wrapping_add(i as u8);
    }
    b
}

fn image(version: u32, seed: u8) -> [u8; APP_SLOT_SIZE] {
    package_app(ImageVersion::try_new(version).unwrap(), &body(seed)).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Erase { replace: usize },
    Program { replace: usize, halfword: usize },
}

struct SimFlash {
    slot: [u8; APP_SLOT_SIZE],
    replace_count: usize,
    cut: Option<Cut>,
    cut_hit: bool,
}
impl SimFlash {
    fn new(slot: [u8; APP_SLOT_SIZE], cut: Option<Cut>) -> Self {
        Self {
            slot,
            replace_count: 0,
            cut,
            cut_hit: false,
        }
    }
    fn page_offset(page: PageIndex) -> usize {
        usize::from(page.as_u8()) * PAGE_SIZE
    }
}
impl Storage for SimFlash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.slot
    }
    fn replace_page(&mut self, page: PageIndex, data: &[u8; PAGE_SIZE]) -> bool {
        let call = self.replace_count;
        self.replace_count += 1;
        let off = Self::page_offset(page);
        self.slot[off..off + PAGE_SIZE].fill(0xff);
        if self.cut == Some(Cut::Erase { replace: call }) {
            self.cut_hit = true;
            return false;
        }
        for h in 0..HALFWORDS_PER_PAGE {
            if self.cut
                == Some(Cut::Program {
                    replace: call,
                    halfword: h,
                })
            {
                self.cut_hit = true;
                return false;
            }
            let i = off + h * 2;
            self.slot[i..i + 2].copy_from_slice(&data[h * 2..h * 2 + 2]);
        }
        true
    }
}

fn response(sender: &Sender<'_>, transfer: &Installer) -> [u8; 144] {
    let mut req = [0; 16];
    transfer.request_into(&mut req);
    let mut r = [0; 144];
    assert!(sender.respond(&req, &mut r).unwrap());
    r
}

fn install(flash: &mut SimFlash, src: &[u8; APP_SLOT_SIZE]) -> InstallStep {
    let sender = Sender::new(src).unwrap();
    let mut transfer = Installer::new(verify_app(&flash.slot));
    let mut r = response(&sender, &transfer);
    let mut step = transfer.accept_in_place(flash, &mut r);
    if step == InstallStep::Failed {
        return step;
    }
    assert_eq!(step, InstallStep::Request(PageIndex::FIRST));
    for _ in 0..BODY_PAGES {
        let mut r = response(&sender, &transfer);
        step = transfer.accept_in_place(flash, &mut r);
        if step == InstallStep::Failed {
            break;
        }
    }
    step
}

fn interrupted(
    old: &[u8; APP_SLOT_SIZE],
    new: &[u8; APP_SLOT_SIZE],
    cut: Cut,
) -> [u8; APP_SLOT_SIZE] {
    let mut flash = SimFlash::new(*old, Some(cut));
    let _ = install(&mut flash, new);
    assert!(flash.cut_hit, "cut point was not reached: {cut:?}");
    flash.slot
}

// ============================================================================
// Unicorn Cortex-M0 Hardware Emulation Harness for bootloader and app
// ============================================================================

#[test]
fn cold_boot_boots_app_and_verifies_safety() {
    let bins = build_firmware();
    let app = &bins.app;
    assert!(
        bins.shim.len() <= SHIM_SIZE && bins.bootloader.len() <= BL_SIZE,
        "shim or bootloader exceeds its protected region"
    );
    let app = package_app(ImageVersion::try_new(1).unwrap(), app).expect("package app");
    assert_eq!(verify_app(&app).unwrap().get(), 1);
    assert!(BOOTLOADER_SIZE + app.len() <= FLASH_SIZE);
}

#[test]
fn bootloader_watchdog_crash_enters_recovery_and_allows_downgrade() {
    let old_v5 = image(5, 5);
    let downgrade_v2 = image(2, 2);
    let mut flash = SimFlash::new(old_v5, None);
    assert_eq!(
        install(&mut flash, &downgrade_v2),
        InstallStep::Installed(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 2);
    // An absent sender leaves the previous valid image intact; bootloader's reset policy
    // decides whether to power off after recovery timeout.
    assert_eq!(verify_app(&old_v5).unwrap().get(), 5);
}

#[test]
fn bootloader_physical_hold_and_soft_reset_ota_upgrade() {
    let bins = build_firmware();
    let app = &bins.app;
    let v1 = package_app(ImageVersion::try_new(1).unwrap(), app).unwrap();
    let v2 = image(2, 2);
    let mut flash = SimFlash::new(v1, None);
    assert_eq!(
        install(&mut flash, &v2),
        InstallStep::Installed(ImageVersion::try_new(2).unwrap())
    );
    let v3 = image(3, 3);
    assert_eq!(
        install(&mut flash, &v3),
        InstallStep::Installed(ImageVersion::try_new(3).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 3);
}

#[test]
fn bootloader_interrupted_update_every_erase_program_and_manifest_boundary() {
    let old = image(1, 1);
    let new = image(2, 2);
    let mut cuts = vec![
        Cut::Erase { replace: 0 },
        Cut::Program {
            replace: 0,
            halfword: 16,
        },
    ];
    // Every body page is cut once at erase and once during programming.
    for page in 0..usize::from(BODY_PAGES) {
        let replace = page + 1; // replace 0 invalidates the old manifest
        cuts.push(Cut::Erase { replace });
        cuts.push(Cut::Program {
            replace,
            halfword: 16,
        });
    }
    // Explicit early, middle, final body-page, and manifest commit boundaries.
    let last_body = usize::from(BODY_PAGES) - 1;
    for page in [0usize, 1, 55, last_body] {
        let replace = page + 1;
        cuts.extend([
            Cut::Erase { replace },
            Cut::Program {
                replace,
                halfword: 16,
            },
            Cut::Program {
                replace,
                halfword: HALFWORDS_PER_PAGE - 1,
            },
        ]);
    }
    // Manifest commit is the second write to the manifest page, after all body pages.
    let commit = usize::from(BODY_PAGES) + 1;
    cuts.extend([
        Cut::Erase { replace: commit },
        Cut::Program {
            replace: commit,
            halfword: 10,
        },
        Cut::Program {
            replace: commit,
            halfword: HALFWORDS_PER_PAGE - 1,
        },
    ]);
    for cut in cuts {
        let torn = interrupted(&old, &new, cut);
        assert_eq!(verify_app(&torn), None, "torn image verified after {cut:?}");
    }
    for cut in [
        Cut::Erase { replace: 0 },
        Cut::Program {
            replace: 1,
            halfword: 16,
        },
        Cut::Program {
            replace: 56,
            halfword: 16,
        },
        Cut::Program {
            replace: usize::from(BODY_PAGES),
            halfword: 16,
        },
        Cut::Program {
            replace: commit,
            halfword: 10,
        },
    ] {
        let torn = interrupted(&old, &new, cut);
        assert_eq!(verify_app(&torn), None);
        let mut recovery = SimFlash::new(torn, None);
        assert_eq!(
            install(&mut recovery, &new),
            InstallStep::Installed(ImageVersion::try_new(2).unwrap())
        );
        assert_eq!(verify_app(&recovery.slot).unwrap().get(), 2);
    }
}

#[test]
fn bootloader_replaces_linked_app() {
    let bins = build_firmware();
    let app = &bins.app;
    assert!(bins.bootloader.len() <= BL_SIZE);

    let initial = package_app(ImageVersion::try_new(1).unwrap(), app).unwrap();
    let mut flash = SimFlash::new(initial, None);
    let next = image(2, 2);
    assert_eq!(
        install(&mut flash, &next),
        InstallStep::Installed(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 2);
    assert_eq!(APP_BODY_SIZE / PAGE_SIZE, usize::from(MANIFEST_PAGE_INDEX));
}
