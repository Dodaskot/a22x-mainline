//! Optional local owner for the D18 timed power lease. The controller's
//! existing hold/release lines remain unchanged. No broker without --wake.
use super::err;
use a22x_ims_worker::{
    registration::Lease,
    wake::{Outcome, Power, PowerPort},
    Binding,
};
use std::io;

pub(super) trait Port: PowerPort {
    /// Opaque name of one new, timed hold. No identifier is persisted.
    fn name() -> Option<u64>;
    fn finish(&mut self);
}

pub(super) struct Broker<P: Port> {
    owner: Binding,
    power: Power,
    port: P,
}

impl<P: Port> Broker<P> {
    pub fn new(owner: Binding, port: P) -> io::Result<Self> {
        Ok(Self {
            owner,
            port,
            power: Power::new(owner).map_err(err)?,
        })
    }

    pub fn apply(&mut self, lease: Lease) -> io::Result<Option<Outcome>> {
        let result = self
            .power
            .try_apply(self.owner, lease, P::name, &mut self.port);
        self.port.finish();
        result.map_err(err)
    }
}

impl<P: Port> Drop for Broker<P> {
    fn drop(&mut self) {
        // A broken action pipe cannot cancel an already submitted local
        // hold. Its lifetime is bounded even when the last receipt is lost.
        let _ = self.power.close(self.owner, &mut self.port);
        self.port.finish();
    }
}

pub(super) use crate::power_socket::Linux;

impl Port for Linux {
    fn name() -> Option<u64> {
        Linux::name()
    }

    fn finish(&mut self) {
        Linux::finish(self)
    }
}
