// Copyright 2026 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use cosmic_settings_audio_client::{self as audio_client, Availability, NodeInfo, RouteInfo};
use intmap::IntMap;

pub type DeviceId = u32;
pub type NodeId = u32;

#[derive(Debug, Default)]
pub struct Model {
    pub device_routes: IntMap<DeviceId, Vec<RouteInfo>>,
    pub node_devices: IntMap<NodeId, Option<u32>>,
    pub sinks: Nodes,
    pub sources: Nodes,
    pub active_sink: ActiveNode,
    pub active_source: ActiveNode,
    pub default_sink: Option<NodeId>,
    pub default_source: Option<NodeId>,
}

#[derive(Debug, Default)]
pub struct Nodes {
    active: Option<usize>,
    pub sorted_display: Box<[Arc<str>]>,
    pub sorted_index: Box<[u16]>,
    pub balance: Vec<Option<f32>>,
    pub card_profile_device: Vec<Option<u32>>,
    pub description: Vec<String>,
    /// WMDE: the number the label puts before the description, 1 without one.
    pub number: Vec<u32>,
    pub devices: Vec<Option<NodeId>>,
    pub display: Vec<Arc<str>>,
    pub mute: Vec<bool>,
    pub name: Vec<String>,
    pub id: Vec<NodeId>,
    pub volume: Vec<u32>,
}

impl Nodes {
    pub fn active(&self) -> Option<usize> {
        self.active.and_then(|active| {
            self.sorted_index
                .iter()
                .position(|idx| *idx as usize == active)
        })
    }

    pub fn dropdown_sort(&mut self) {
        let mut enumerated_displays = self
            .display
            .clone()
            .into_iter()
            .enumerate()
            .map(|(index, display)| (index as u16, display))
            .collect::<Vec<_>>();
        // WMDE: twins stand together, the one without a number first.
        enumerated_displays.sort_by_cached_key(|(index, display)| {
            let index = *index as usize;
            sort_key(display, &self.description[index], self.number[index])
        });
        let (indexes, displays): (Vec<_>, Vec<_>) = enumerated_displays.into_iter().unzip();
        self.sorted_display = displays.into_boxed_slice();
        self.sorted_index = indexes.into_boxed_slice();
    }

    pub fn remove(&mut self, node_id: u32) -> bool {
        let Some(pos) = self.id.iter().position(|id| node_id == *id) else {
            return false;
        };
        self.balance.remove(pos);
        self.card_profile_device.remove(pos);
        self.description.remove(pos);
        self.number.remove(pos);
        self.devices.remove(pos);
        self.display.remove(pos);
        self.mute.remove(pos);
        self.name.remove(pos);
        self.id.remove(pos);
        self.volume.remove(pos);
        self.dropdown_sort();
        match self.active {
            Some(active) if active == pos => self.active = None,
            Some(active) if active > pos => self.active = Some(active - 1),
            _ => {}
        }
        true
    }
}

#[derive(Debug, Default)]
pub struct ActiveNode {
    pub volume_text: String,
    pub volume: u32,
    pub mute: bool,
}

impl Model {
    pub fn update(&mut self, event: audio_client::Event) {
        tracing::debug!(?event, "update");
        match event {
            audio_client::Event::NodeMute(node_id, mute) => {
                if let Some(pos) = self.sinks.id.iter().position(|id| node_id == *id) {
                    self.sinks.mute[pos] = mute;
                    if self.sinks.active == Some(pos) {
                        self.active_sink.mute = mute;
                    }
                } else if let Some(pos) = self.sources.id.iter().position(|id| node_id == *id) {
                    self.sources.mute[pos] = mute;
                    if self.sources.active == Some(pos) {
                        self.active_source.mute = mute;
                    }
                }
            }

            audio_client::Event::NodeVolume(node_id, volume, balance) => {
                if let Some(pos) = self.sinks.id.iter().position(|id| node_id == *id) {
                    self.sinks.volume[pos] = volume;
                    self.sinks.balance[pos] = balance;
                    if self.default_sink.as_ref().is_some_and(|&id| id == node_id)
                        && let Some(pos) = self.sinks.active
                    {
                        self.active_sink.mute = self.sinks.mute[pos];
                        self.active_sink.volume = self.sinks.volume[pos];
                        self.active_sink.volume_text = self.active_sink.volume.to_string();
                    }
                } else if let Some(pos) = self.sources.id.iter().position(|id| node_id == *id) {
                    self.sources.volume[pos] = volume;
                    self.sources.balance[pos] = balance;
                    if self
                        .default_source
                        .as_ref()
                        .is_some_and(|&id| id == node_id)
                        && let Some(pos) = self.sources.active
                    {
                        self.active_source.mute = self.sources.mute[pos];
                        self.active_source.volume = self.sources.volume[pos];
                        self.active_source.volume_text = self.active_source.volume.to_string();
                    }
                }
            }

            audio_client::Event::DefaultSink(node_id) => {
                self.default_sink = Some(node_id);
                if let Some(pos) = self.sinks.id.iter().position(|&id| id == node_id) {
                    self.sinks.active = Some(pos);
                    self.active_sink.mute = self.sinks.mute[pos];
                    self.active_sink.volume = self.sinks.volume[pos];
                    self.active_sink.volume_text = self.active_sink.volume.to_string();
                }
            }

            audio_client::Event::DefaultSource(node_id) => {
                self.default_source = Some(node_id);
                if let Some(pos) = self.sources.id.iter().position(|&id| id == node_id) {
                    self.sources.active = Some(pos);
                    self.active_source.mute = self.sources.mute[pos];
                    self.active_source.volume = self.sources.volume[pos];
                    self.active_source.volume_text = self.active_source.volume.to_string();
                }
            }

            audio_client::Event::Node(node_id, node) => {
                self.node_devices.insert(node_id, node.device_id);
                if node.is_sink {
                    let pos = if let Some(pos) = self.sinks.id.iter().position(|&id| id == node_id)
                    {
                        self.sinks.description[pos] = self.translate(shown_label(&node));
                        self.sinks.number[pos] = twin_number(&node);
                        self.sinks.name[pos] = node.name;
                        self.sinks.card_profile_device[pos] = node.card_profile_device;
                        pos
                    } else {
                        self.sinks.display.push(Arc::default());
                        self.sinks
                            .description
                            .push(self.translate(shown_label(&node)));
                        self.sinks.number.push(twin_number(&node));
                        self.sinks.id.push(node_id);
                        self.sinks.volume.push(0);
                        self.sinks.balance.push(None);
                        self.sinks.mute.push(false);
                        self.sinks.name.push(node.name);
                        self.sinks.devices.push(node.device_id);
                        self.sinks
                            .card_profile_device
                            .push(node.card_profile_device);
                        self.sinks.id.len() - 1
                    };

                    self.sinks.display[pos] = node
                        .device_id
                        .zip(node.card_profile_device)
                        .and_then(|(device_id, node_card_profile_device)| {
                            let routes = self.device_routes.get(device_id)?;
                            for route in routes {
                                if matches!(route.availability, Availability::No) || !route.is_sink
                                {
                                    continue;
                                }

                                if route.devices.contains(&node_card_profile_device) {
                                    return Some(node_name(
                                        &self.translate(&route.description),
                                        &self.sinks.description[pos],
                                    ));
                                }
                            }

                            None
                        })
                        .unwrap_or_else(|| {
                            node_name(
                                &node.device_profile_description,
                                &self.sinks.description[pos],
                            )
                        });

                    self.sinks.dropdown_sort();

                    if let Some(default_node_id) = self.default_sink
                        && default_node_id == node_id
                    {
                        self.sinks.active = Some(pos);
                        self.active_sink.mute = self.sinks.mute[pos];
                        self.active_sink.volume = self.sinks.volume[pos];
                        self.active_sink.volume_text = self.active_sink.volume.to_string();
                    }
                } else {
                    let pos =
                        if let Some(pos) = self.sources.id.iter().position(|&id| id == node_id) {
                            self.sources.description[pos] = self.translate(shown_label(&node));
                            self.sources.number[pos] = twin_number(&node);
                            self.sources.name[pos] = node.name;
                            self.sources.card_profile_device[pos] = node.card_profile_device;
                            pos
                        } else {
                            self.sources
                                .description
                                .push(self.translate(shown_label(&node)));
                            self.sources.number.push(twin_number(&node));
                            self.sources.display.push(Arc::default());
                            self.sources.id.push(node_id);
                            self.sources.volume.push(0);
                            self.sources.balance.push(None);
                            self.sources.mute.push(false);
                            self.sources.name.push(node.name);
                            self.sources.devices.push(node.device_id);
                            self.sources
                                .card_profile_device
                                .push(node.card_profile_device);
                            self.sources.id.len() - 1
                        };

                    let name = match node.device_id.zip(node.card_profile_device).map(
                        |(device_id, card_profile_device)| {
                            input_route(self.device_routes.get(device_id), card_profile_device)
                        },
                    ) {
                        Some(InputRoute::Unplugged) => None,
                        Some(InputRoute::Route(route)) => Some(node_name(
                            &self.translate(&route.description),
                            &self.sources.description[pos],
                        )),
                        Some(InputRoute::None) | None => Some(node_name(
                            &node.device_profile_description,
                            &self.sources.description[pos],
                        )),
                    };

                    if let Some(name) = name {
                        self.sources.display[pos] = name;
                        self.sources.dropdown_sort();
                    } else {
                        // Remove sources that are unplugged.
                        self.sources.remove(node_id);
                        return;
                    }

                    if let Some(default_node_id) = self.default_source
                        && default_node_id == node_id
                    {
                        self.sources.active = Some(pos);
                        self.active_source.mute = self.sources.mute[pos];
                        self.active_source.volume = self.sources.volume[pos];
                        self.active_source.volume_text = self.active_source.volume.to_string();
                    }
                }
            }

            audio_client::Event::ActiveRoute(device_id, _index, route) => {
                self.update_device_names(device_id, &route);
            }

            audio_client::Event::Route(device_id, index, route) => {
                let routes = self.device_routes.entry(device_id).or_default();
                if index == 0 {
                    *routes = vec![route];
                } else {
                    if routes.len() < index as usize + 1 {
                        let additional = (index as usize + 1) - routes.capacity();
                        routes.reserve_exact(additional);
                        routes.extend(std::iter::repeat_n(RouteInfo::default(), additional));
                    }
                    routes[index as usize] = route;
                }
            }

            audio_client::Event::RemoveNode(node_id) => {
                self.node_devices.remove(node_id);

                if !self.sinks.remove(node_id) {
                    self.sources.remove(node_id);
                }
            }

            audio_client::Event::RemoveDevice(device_id) => {
                self.device_routes.remove(device_id);
            }

            _ => (),
        }
    }

    fn update_device_names(&mut self, device_id: DeviceId, route: &RouteInfo) {
        if matches!(route.availability, Availability::No) {
            return;
        }

        let compatible_nodes = self.node_devices.iter().filter_map(|(node, &dev_id)| {
            if dev_id? == device_id {
                Some(node)
            } else {
                None
            }
        });

        if route.is_sink {
            for n_id in compatible_nodes {
                let Some(pos) = self.sinks.id.iter().position(|&node| node == n_id) else {
                    continue;
                };

                let Some(card_profile_device) = self.sinks.card_profile_device[pos] else {
                    continue;
                };

                if route.devices.contains(&card_profile_device) {
                    self.sinks.display[pos] = node_name(
                        &self.translate(&route.description),
                        &self.sinks.description[pos],
                    );
                    self.sinks.dropdown_sort();
                    break;
                }
            }
        } else {
            for n_id in compatible_nodes {
                let Some(pos) = self.sources.id.iter().position(|&node| node == n_id) else {
                    continue;
                };

                let Some(card_profile_device) = self.sources.card_profile_device[pos] else {
                    continue;
                };

                if route.devices.contains(&card_profile_device) {
                    self.sources.display[pos] = node_name(
                        &self.translate(&route.description),
                        &self.sources.description[pos],
                    );
                    self.sources.dropdown_sort();
                    break;
                }
            }
        }
    }

    pub fn translate(&self, description: &str) -> String {
        description
            .replace("High Definition", "HD")
            .replace("DisplayPort", "DP")
            .replace("Controller", "")
    }
}

/// WMDE: what the routes of its device say about an input.
#[derive(Debug)]
enum InputRoute<'a> {
    /// An available route names the input: its name goes before the node's.
    Route(&'a RouteInfo),
    /// Routes name the input, but none is available: nothing is plugged in.
    Unplugged,
    /// No route names the input - the Pro Audio profile, a card without routes, or a node
    /// that comes before the routes of a card just plugged in. It is listed, as an output.
    None,
}

fn input_route(routes: Option<&Vec<RouteInfo>>, card_profile_device: u32) -> InputRoute<'_> {
    let mut named = false;
    for route in routes.into_iter().flatten() {
        if route.is_sink || !route.devices.contains(&card_profile_device) {
            continue;
        }
        if matches!(route.availability, Availability::No) {
            named = true;
            continue;
        }
        return InputRoute::Route(route);
    }
    if named {
        InputRoute::Unplugged
    } else {
        InputRoute::None
    }
}

/// WMDE: the audio server's label, which numbers identical devices (`2- USB Audio Device`),
/// or the description from a server that sends no label.
fn shown_label(node: &NodeInfo) -> &str {
    if node.label.is_empty() {
        &node.description
    } else {
        &node.label
    }
}

/// WMDE: the number in the label of a twin (`2- USB Audio Device`), 1 for the first one.
fn twin_number(node: &NodeInfo) -> u32 {
    node.label
        .strip_suffix(node.description.as_str())
        .and_then(|number| number.strip_suffix("- "))
        .and_then(|number| number.parse().ok())
        .unwrap_or(1)
}

/// WMDE: a row sorts by its text without the number of a twin, then by that number.
/// `description` is the end of `display`, after the route.
fn sort_key(display: &str, description: &str, number: u32) -> (String, u32) {
    let unnumbered = display.strip_suffix(description).and_then(|route| {
        let name = description.strip_prefix(&format!("{number}- "))?;
        Some([route, name].concat())
    });
    match unnumbered {
        Some(text) if number > 1 => (text, number),
        _ => (display.to_owned(), number),
    }
}

fn node_name(route: &str, node: &str) -> Arc<str> {
    if route.is_empty() {
        node.to_owned()
    } else {
        [route, " - ", node].concat()
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(devices: &[u32], availability: Availability) -> RouteInfo {
        RouteInfo {
            description: "Mic".into(),
            devices: devices.to_vec(),
            availability,
            ..RouteInfo::default()
        }
    }

    /// An output without a card: its row is the profile, then the label.
    fn output(id: u32, profile: &str, description: &str, label: &str) -> audio_client::Event {
        audio_client::Event::Node(
            id,
            NodeInfo {
                name: String::new(),
                description: description.into(),
                device_profile_description: profile.into(),
                device_id: None,
                card_profile_device: None,
                is_sink: true,
                label: label.into(),
            },
        )
    }

    /// The outputs of the sound bench, and enough twins to tell 2 from 10.
    #[test]
    fn twins_stand_together_in_the_order_of_their_numbers() {
        const USB: &str = "USB Audio Device";
        let mut model = Model::default();
        for (id, profile, description, label) in [
            (1, "", USB, "10- USB Audio Device"),
            (2, "Analog Output", "Loopback", "2- Loopback"),
            (3, "", USB, "2- USB Audio Device"),
            (4, "", "Dock Headphones", "Dock Headphones"),
            (5, "Analog Output", "Loopback", "Loopback"),
            (6, "", USB, USB),
            (7, "Analog Output / Speaker", "Built-in Audio", ""),
        ] {
            model.update(output(id, profile, description, label));
        }
        let rows: Vec<&str> = model
            .sinks
            .sorted_display
            .iter()
            .map(|row| &**row)
            .collect();
        assert_eq!(
            rows,
            [
                "Analog Output - Loopback",
                "Analog Output - 2- Loopback",
                "Analog Output / Speaker - Built-in Audio",
                "Dock Headphones",
                "USB Audio Device",
                "2- USB Audio Device",
                "10- USB Audio Device",
            ]
        );
        let ids: Vec<u32> = model
            .sinks
            .sorted_index
            .iter()
            .map(|&index| model.sinks.id[index as usize])
            .collect();
        assert_eq!(ids, [5, 2, 7, 4, 6, 3, 1]);
    }

    /// A name that starts like a number is no twin.
    #[test]
    fn only_the_label_numbers_a_twin() {
        assert_eq!(
            sort_key("2- Channel DAC", "2- Channel DAC", 1),
            ("2- Channel DAC".to_owned(), 1)
        );
    }

    /// The audio server sends the node again when a twin comes or goes.
    #[test]
    fn a_new_label_renames_the_row() {
        let mut model = Model::default();
        model.update(output(1, "", "Loopback", ""));
        assert_eq!(&*model.sinks.sorted_display[0], "Loopback");
        model.update(output(1, "", "Loopback", "2- Loopback"));
        assert_eq!(model.sinks.sorted_display.len(), 1);
        assert_eq!(&*model.sinks.sorted_display[0], "2- Loopback");
    }

    fn is_route(found: InputRoute<'_>, route: &RouteInfo) -> bool {
        matches!(found, InputRoute::Route(found) if std::ptr::eq(found, route))
    }

    #[test]
    fn an_available_route_names_the_input() {
        let routes = vec![input(&[1], Availability::Yes)];
        assert!(is_route(input_route(Some(&routes), 1), &routes[0]));
    }

    #[test]
    fn an_input_whose_routes_are_all_unavailable_is_unplugged() {
        let routes = vec![input(&[1], Availability::No)];
        assert!(matches!(
            input_route(Some(&routes), 1),
            InputRoute::Unplugged
        ));
    }

    #[test]
    fn an_unavailable_route_does_not_hide_an_available_one() {
        let routes = vec![
            input(&[1], Availability::No),
            input(&[1], Availability::Unknown),
        ];
        assert!(is_route(input_route(Some(&routes), 1), &routes[1]));
    }

    /// Pro Audio: the nodes have card profile devices that no route names.
    #[test]
    fn an_input_no_route_names_is_listed() {
        let routes = vec![input(&[0], Availability::No)];
        assert!(matches!(input_route(Some(&routes), 3), InputRoute::None));
    }

    /// A card just plugged in: its node can come before its routes.
    #[test]
    fn an_input_of_a_device_without_routes_is_listed() {
        assert!(matches!(input_route(None, 0), InputRoute::None));
    }

    #[test]
    fn output_routes_say_nothing_about_an_input() {
        let mut output = input(&[1], Availability::No);
        output.is_sink = true;
        assert!(matches!(
            input_route(Some(&vec![output]), 1),
            InputRoute::None
        ));
    }
}
