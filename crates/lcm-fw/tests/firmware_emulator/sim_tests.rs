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
}
impl Storage for SimFlash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.slot
    }
    fn erase_page(&mut self, page: PageIndex) -> bool {
        let call = self.replace_count;
        self.replace_count += 1;
        self.slot[page.byte_range()].fill(0xff);
        if self.cut == Some(Cut::Erase { replace: call }) {
            self.cut_hit = true;
            return false;
        }
        true
    }
    fn replace_page(&mut self, page: PageIndex, data: &[u8; PAGE_SIZE]) -> bool {
        let call = self.replace_count;
        if !self.erase_page(page) {
            return false;
        }
        let (dst, _) = self.slot[page.byte_range()].as_chunks_mut::<2>();
        for (halfword, (target, source)) in dst.iter_mut().zip(data.as_chunks::<2>().0).enumerate()
        {
            if self.cut
                == Some(Cut::Program {
                    replace: call,
                    halfword,
                })
            {
                self.cut_hit = true;
                return false;
            }
            *target = *source;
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
fn linked_app_can_be_packaged_within_flash_layout() {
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
fn protocol_installer_allows_downgrade_from_verified_app() {
    let old_v5 = image(5, 5);
    let downgrade_v2 = image(2, 2);
    let mut flash = SimFlash::new(old_v5, None);
    assert_eq!(
        install(&mut flash, &downgrade_v2),
        InstallStep::Installed(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 2);
}

#[test]
fn protocol_installer_accepts_sequential_upgrades() {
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
fn protocol_invalidation_has_no_program_phase() {
    let mut flash = SimFlash::new(
        image(1, 1),
        Some(Cut::Program {
            replace: 0,
            halfword: 0,
        }),
    );
    let next = image(2, 2);
    assert_eq!(
        install(&mut flash, &next),
        InstallStep::Installed(ImageVersion::try_new(2).unwrap())
    );
    assert!(!flash.cut_hit);
    assert_eq!(flash.slot, next);
}

#[test]
fn protocol_installer_invalidates_torn_updates_and_recovers() {
    let old = image(1, 1);
    let new = image(2, 2);
    let mut cuts = vec![Cut::Erase { replace: 0 }];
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
fn protocol_installer_replaces_linked_app_package() {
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
