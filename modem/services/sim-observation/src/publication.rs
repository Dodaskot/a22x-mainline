// SPDX-License-Identifier: MIT
//! Ordered publication intents. The external adapter owns all handles.
//! Each handle belongs to the bus serial on which it was registered.
use crate::{Display, Error, Interface, Objects, Property, MODEM2, SIM2};
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Layer {
    Plane,
    Services,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Layers {
    pub plane: bool,
    pub services: bool,
}
impl Layers {
    fn iter(self) -> impl Iterator<Item = Layer> {
        [
            self.plane.then_some(Layer::Plane),
            self.services.then_some(Layer::Services),
        ]
        .into_iter()
        .flatten()
    }
}
/// Added and Removed contain MODEM2 interfaces only, in declaration order.
pub enum Signal<'a> {
    Added(&'a [Interface]),
    Removed(&'a [&'static str]),
    Changed {
        path: &'static str,
        name: &'static str,
        properties: &'a [Property],
    },
    StateChanged {
        before: i32,
        after: i32,
        reason: u32,
    },
}
/// No default submission, radio work or dynamic XML from an untrusted source.
/// Layers wrap the observer's refusal handler in Plane, Services order.
pub trait Publisher {
    fn register(
        &mut self,
        bus: u64,
        interface: &Interface,
        xml: &str,
        layers: Layers,
    ) -> Result<NonZeroU32, Error>;
    fn unregister(&mut self, bus: u64, id: NonZeroU32);
    fn emit(&mut self, bus: u64, signal: Signal<'_>) -> Result<(), Error>;
    fn layers(&self) -> Layers {
        Layers::default()
    }
    fn overlay(
        &mut self,
        _layer: Layer,
        _objects: &mut Objects,
        _fresh: bool,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn extend(
        &mut self,
        _layer: Layer,
        _interface: &Interface,
        _xml: &mut String,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn owns_preparation(&self) -> bool {
        false
    }
    fn cancel_preparation(&mut self) {}
    fn has_authority(&self) -> bool {
        false
    }
    fn withdraw_authority(&mut self) {}
    fn inbox_leaving(&mut self) -> Option<Inbox> {
        None
    }
    fn inbox_valid(&mut self) -> bool {
        false
    }
    fn close_inbox(&mut self) {}
    fn warning(&mut self) {}
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Inbox {
    pub secondary_only: bool,
    pub updating: bool,
    pub mask: u32,
}

#[derive(Default)]
pub struct Publication {
    bus: u64,
    objects: Objects,
    handles: Vec<NonZeroU32>,
}
impl Publication {
    /// Commit the new tuple before notifying. A lost notification cannot
    /// restore the previous observation or cause a second emission.
    pub(crate) fn signal_set(&mut self, quality: crate::Quality, sink: &mut impl Publisher) {
        if let Some(property) = self.objects.set_quality(quality) {
            let _ = sink.emit(
                self.bus,
                Signal::Changed {
                    path: MODEM2,
                    name: crate::MM_MODEM,
                    properties: &[property],
                },
            );
        }
    }

    pub fn objects(&self) -> &Objects {
        &self.objects
    }
    pub fn handles(&self) -> &[NonZeroU32] {
        &self.handles
    }
    pub fn bus(&self) -> u64 {
        self.bus
    }
    pub fn published(&self) -> bool {
        !self.handles.is_empty()
    }

    pub fn publish(
        &mut self,
        bus: u64,
        view: Display,
        sink: &mut impl Publisher,
    ) -> Result<(), Error> {
        if self.published() || bus == 0 {
            return Err(Error::WrongState);
        }
        let mut objects = Objects::from_display(view);
        let layers = sink.layers();
        for layer in layers.iter() {
            sink.overlay(layer, &mut objects, true)?;
        }
        let mut ids = Vec::with_capacity(objects.interfaces().len());
        for path in [SIM2, MODEM2] {
            for interface in objects.interfaces().iter().filter(|i| i.path == path) {
                let mut xml = interface.xml(view.capabilities == 4);
                let result = layers
                    .iter()
                    .try_for_each(|layer| sink.extend(layer, interface, &mut xml))
                    .and_then(|_| sink.register(bus, interface, &xml, layers));
                match result {
                    Ok(id) => ids.push(id),
                    Err(error) => {
                        for id in ids.into_iter().rev() {
                            sink.unregister(bus, id);
                        }
                        return Err(error);
                    }
                }
            }
        }
        self.handles = ids;
        self.objects = objects;
        self.bus = bus;
        let interfaces = self.objects.interfaces();
        let n = interfaces.partition_point(|i| i.path == MODEM2);
        sink.emit(bus, Signal::Added(&interfaces[..n]))
    }

    pub fn revise(
        &mut self,
        view: Display,
        fresh: bool,
        sink: &mut impl Publisher,
    ) -> Result<(), Error> {
        if !self.published() {
            return Err(Error::WrongState);
        }
        let mut objects = Objects::from_display(view);
        for layer in sink.layers().iter() {
            sink.overlay(layer, &mut objects, fresh)?;
        }
        // Changing the exported schema needs an explicit withdraw + publish.
        // Keep the registered schema intact on failure so withdrawal still
        // names exactly the interfaces that were actually exported.
        if self.objects.interfaces().len() != objects.interfaces().len() {
            return Err(Error::Protocol);
        }
        let mut changes = Vec::new();
        for interface in objects.interfaces() {
            let prior = self
                .objects
                .find(interface.path, interface.name)
                .ok_or(Error::Protocol)?;
            if interface.properties.len() != prior.properties.len() {
                return Err(Error::Protocol);
            }
            let mut changed = Vec::new();
            for &(key, value) in &interface.properties {
                let before = prior.get(key).ok_or(Error::Protocol)?;
                if before.signature() != value.signature() {
                    return Err(Error::Protocol);
                }
                if before != value {
                    changed.push((key, value));
                }
            }
            if !changed.is_empty() {
                changes.push((interface.path, interface.name, changed));
            }
        }
        let before = self.objects.state()?;
        let after = objects.state()?;
        self.objects = objects;
        for (path, name, fields) in changes {
            sink.emit(
                self.bus,
                Signal::Changed {
                    path,
                    name,
                    properties: &fields,
                },
            )?;
        }
        if before != after {
            sink.emit(
                self.bus,
                Signal::StateChanged {
                    before,
                    after,
                    reason: 0,
                },
            )?;
        }
        Ok(())
    }

    pub fn withdraw(&mut self, local: bool, sink: &mut impl Publisher) -> Result<(), Error> {
        if local {
            if let Some(inbox) = sink.inbox_leaving() {
                if inbox.secondary_only
                    || inbox.updating
                    || (sink.inbox_valid() && inbox.mask & 2 != 0)
                {
                    sink.close_inbox();
                }
            }
        }
        let old = std::mem::take(&mut self.objects);
        let bus = std::mem::take(&mut self.bus);
        for id in self.handles.drain(..).rev() {
            sink.unregister(bus, id);
        }
        if old.interfaces().is_empty() {
            return Ok(());
        }
        let interfaces: Vec<_> = old
            .interfaces()
            .iter()
            .filter(|i| i.path == MODEM2)
            .map(|i| i.name)
            .collect();
        let result = sink.emit(bus, Signal::Removed(&interfaces));
        // Loss of the bus must never keep a retiring SIM authorized.
        if sink.owns_preparation() {
            sink.cancel_preparation();
        }
        if sink.has_authority() {
            sink.withdraw_authority();
        }
        result
    }
}

pub fn reject() -> (&'static str, &'static str) {
    (
        "org.freedesktop.ModemManager1.Error.Core.Unsupported",
        "Secondary modem is read-only",
    )
}
