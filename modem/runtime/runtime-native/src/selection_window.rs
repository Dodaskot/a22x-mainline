// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 keeps a single subscription from the start of select until its
//! last check. Never replace a failed observer with a new connection.
use std::cell::Cell;

type Result<T> = core::result::Result<T, &'static str>;

pub(crate) struct Window<W>(Cell<Option<W>>);

impl<W> Window<W> {
    pub(crate) fn begin(select: bool, open: impl FnOnce() -> Result<W>) -> Result<Self> {
        Ok(Self(Cell::new(if select { Some(open()?) } else { None })))
    }

    pub(crate) fn capture<T>(&self, check: impl FnOnce(W) -> Result<(W, T)>) -> Result<T> {
        let held = self.0.take().ok_or("selection-watch-unavailable")?;
        let (held, proof) = check(held)?;
        self.0.set(Some(held));
        Ok(proof)
    }

    pub(crate) fn finish(self, check: impl FnOnce(W) -> Result<()>) -> Result<()> {
        check(self.0.into_inner().ok_or("selection-watch-unavailable")?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provision_and_inspection_do_not_open_a_channel() {
        let off = Window::<()>::begin(false, || panic!()).unwrap();
        assert_eq!(
            off.capture::<()>(|_| panic!()),
            Err("selection-watch-unavailable")
        );
        assert_eq!(off.finish(|_| panic!()), Err("selection-watch-unavailable"));
    }

    #[test]
    fn a_claim_and_release_between_free_samples_consumes_the_observer() {
        for name in ["org.ofono", "org.freedesktop.ModemManager1"] {
            let queued = Cell::new(None);
            let held = Window::begin(true, || Ok(&queued)).unwrap();
            let free = |q: &Cell<Option<&'static str>>| {
                assert!(core::ptr::eq(q, &queued));
                q.take().map_or(Ok(()), Err)
            };
            let review = held.capture(|q| {
                free(q)?;
                Ok((q, "free"))
            });
            assert_eq!(review, Ok("free"));
            // Simulated scheduler pause. The second sample would also say
            // free, but the same listener still has the intervening event.
            queued.set(Some(name));
            let publish = held.capture(|q| {
                free(q)?;
                Ok((q, "free"))
            });
            assert_eq!(publish, Err(name));
            assert!(held.capture::<()>(|_| panic!()).is_err());
            assert!(held.finish(|_| panic!()).is_err());
        }
    }

    #[test]
    fn final_barrier_failure_is_terminal_even_after_two_successful_checks() {
        for last in [Ok(()), Err("disconnected")] {
            let held = Window::begin(true, || Ok(0)).unwrap();
            for expected in [1, 2] {
                assert_eq!(held.capture(|n| Ok((n + 1, n + 1))), Ok(expected));
            }
            assert_eq!(
                held.finish(|n| {
                    assert_eq!(n, 2);
                    last
                }),
                last
            );
        }
    }
}
