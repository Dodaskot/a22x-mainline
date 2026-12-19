//! Synthetic terminal dispositions only. No transport or worker.
use super::{rt, Binding, Error, Published, RefreshCompletion, RefreshEnd, Scope};

fn published(slot: rt::Slot) -> Published {
    Published {
        scope: Scope {
            binding: Binding {
                slot,
                generation: 1,
            },
            worker_epoch: 7,
            registration_epoch: 1,
        },
        ticket: 3,
        until: 100,
    }
}

#[test]
fn terminal_refresh_releases_only_the_transferred_path_once() {
    for slot in rt::Slot::ALL {
        for result in [
            RefreshEnd::Renewed,
            RefreshEnd::Cancelled,
            RefreshEnd::Refused,
            RefreshEnd::Unknown,
        ] {
            for path in [None, Some(11)] {
                let p = published(slot);
                let mut value = Some(RefreshCompletion {
                    ticket: rt::client::Ticket {
                        owner: p.scope.binding,
                        serial: if result == RefreshEnd::Renewed {
                            p.ticket
                        } else {
                            p.ticket + 1
                        },
                        kind: rt::client::Kind::Refresh,
                    },
                    result,
                    release_path: path,
                });
                let mut released = Vec::new();
                for first in [true, false] {
                    let collected = p.collect_refresh(
                        p.scope,
                        |binding| {
                            assert_eq!(binding, p.scope.binding);
                            Ok(value.take())
                        },
                        |id| released.push(id),
                    );
                    if first && result == RefreshEnd::Unknown {
                        assert_eq!(collected, Err(Error::Aborted));
                    } else {
                        assert_eq!(collected, Ok(()));
                    }
                }
                assert!(value.is_none());
                if result == RefreshEnd::Unknown {
                    assert!(released.is_empty());
                } else {
                    assert_eq!(released.as_slice(), path.as_slice());
                }
            }
        }
    }
}

#[test]
fn stale_refresh_owner_cannot_consume_or_retire_a_successors_result() {
    for slot in rt::Slot::ALL {
        let p = published(slot);
        for change in 0..3 {
            let mut other = p.scope;
            match change {
                0 => other.binding.generation += 1,
                1 => other.worker_epoch += 1,
                _ => other.registration_epoch += 1,
            }
            assert_eq!(
                p.collect_refresh(
                    other,
                    |_| panic!("unexpected poll"),
                    |_| panic!("unexpected release")
                ),
                Err(Error::Stale)
            );
        }
        assert_eq!(
            p.collect_refresh(
                p.scope,
                |_| Err(Error::Stale),
                |_| panic!("unexpected release")
            ),
            Err(Error::Stale)
        );
    }
}
