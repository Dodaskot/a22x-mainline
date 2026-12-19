//! Boundary cases for the public receipt interface without the Python driver.
use a22x_sms_receipt::*;

struct Anchor {
    receipt: Shared<Receipt>,
    floor: u64,
}

impl Source for Anchor {
    fn receipt(&self) -> Option<Shared<Receipt>> {
        Some(self.receipt.clone())
    }
    fn completed(&self) -> Option<Shared<Capture>> {
        Some(self.receipt.capture.clone())
    }
    fn owners(&self) -> Option<Shared<Leases>> {
        Some(self.receipt.leases.clone())
    }
    fn parts(&self) -> Option<Shared<Parts>> {
        Some(self.receipt.decoded.clone())
    }
    fn baseline(&self) -> u64 {
        self.floor
    }
}

const SECONDARY: Lease = Lease {
    channel: 195,
    run_ns: 55,
    epoch: 5,
    boundary: 6,
    first: 7,
};

fn anchor(lease: Lease, floor: u64) -> (Context, Anchor) {
    let lease = Shared::new(lease);
    let ctx = Context {
        lease: lease.clone(),
        mask: 2,
        secondary_only: true,
        floor,
    };
    let receipt = Shared::new(Receipt {
        capture: Shared::new(Capture {
            source: Token::new(()),
            lease: lease.clone(),
            event: 7,
            revision: 1,
            rows: vec![],
        }),
        leases: Shared::new([None, Some(lease)]),
        owner_epoch: u32::MAX,
        markers: [None, None],
        arrivals: vec![],
        decoded: Shared::new(vec![]),
        deliveries: Deliveries::default(),
        mask: 2,
    });
    (ctx, Anchor { receipt, floor })
}

#[test]
fn secondary_baseline_is_exact_and_bounded() {
    for floor in [0, 1, 15, 16, 17, u64::MAX] {
        let (ctx, mut src) = anchor(SECONDARY, floor);
        let batch = src.receipt.capture.clone();
        assert_eq!(confirm(&ctx, &src, &batch, None).is_ok(), floor <= 16);
        src.floor ^= 1;
        assert!(confirm(&ctx, &src, &batch, None).is_err());
    }
}

#[test]
fn replacement_is_not_a_replay_even_with_equal_metadata() {
    let (mut ctx, src) = anchor(SECONDARY, 3);
    let batch = &src.receipt.capture;
    let first = confirm(&ctx, &src, batch, None).unwrap();
    let replay = confirm(&ctx, &src, batch, Some(&first)).unwrap();
    assert!(replay.receipt() == first.receipt());
    let other = Shared::new((**batch).clone());
    assert!(confirm(&ctx, &src, &other, Some(&first)).is_err());
    ctx.lease = Shared::new(SECONDARY);
    assert!(confirm(&ctx, &src, batch, Some(&first)).is_err());
}

#[test]
fn impossible_lease_boundaries_reject_an_empty_cut() {
    for lease in [
        Lease {
            channel: 193,
            ..SECONDARY
        },
        Lease {
            run_ns: 0,
            ..SECONDARY
        },
        Lease {
            run_ns: u64::MAX,
            ..SECONDARY
        },
        Lease {
            epoch: 0,
            ..SECONDARY
        },
        Lease {
            boundary: 4,
            ..SECONDARY
        },
        Lease {
            first: 5,
            ..SECONDARY
        },
        Lease {
            first: u64::MAX,
            ..SECONDARY
        },
    ] {
        let (ctx, src) = anchor(lease, 0);
        assert!(confirm(&ctx, &src, &src.receipt.capture, None).is_err());
    }
}
