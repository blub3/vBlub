//! The USB devices of macOS, from its list of all devices (`ioreg`).

use crate::real_disks::{RealDisks, harmless, plist::Value};
use vblub_usb::{
    HID, Interface, STORAGE, Seen, UsbDevice, UsbDevices, UsbSerial, check, proof, sort,
};

fn children(node: &Value) -> &[Value] {
    match node.get("IORegistryEntryChildren") {
        Some(Value::List(children)) => children,
        _ => &[],
    }
}

fn is_device(node: &Value) -> bool {
    node.text("IOObjectClass") == Some("IOUSBHostDevice")
}

/// Calls `see` with everything below a device that belongs to it. What is
/// plugged into a hub does not.
fn visit<'a>(node: &'a Value, see: &mut dyn FnMut(&'a Value)) {
    for child in children(node).iter().filter(|child| !is_device(child)) {
        see(child);
        visit(child, see);
    }
}

fn find_devices<'a>(node: &'a Value, found: &mut Vec<&'a Value>) {
    if is_device(node) {
        found.push(node);
    }
    children(node)
        .iter()
        .for_each(|child| find_devices(child, found));
}

/// Sorts what `ioreg -a -r -l -c IOUSBHostDevice` says.
fn sort_tree(tree: &Value, disks: &Result<RealDisks, String>) -> UsbDevices {
    let mut found = vec![];
    if let Value::List(roots) = tree {
        roots.iter().for_each(|root| find_devices(root, &mut found));
    }
    let devices = found.into_iter().map(|node| {
        let name = [node.text("USB Vendor Name"), node.text("USB Product Name")];
        let name = name.map(|part| harmless(part.unwrap_or(""))).join(" ");
        let name = name.trim().to_string();
        let device = judge(node, &name, disks);
        (name, location(node).ok(), device)
    });
    sort(devices.collect())
}

fn strange(what: &str) -> String {
    format!("macOS tells something strange about it ({what})")
}

fn number(node: &Value, key: &str) -> Result<u64, String> {
    node.number(key).ok_or_else(|| strange(key))
}

fn location(node: &Value) -> Result<u32, String> {
    let location = number(node, "locationID")?;
    u32::try_from(location).map_err(|_| strange("locationID"))
}

fn judge(node: &Value, name: &str, disks: &Result<RealDisks, String>) -> Result<UsbDevice, String> {
    let short = |key: &str| u16::try_from(number(node, key)?).map_err(|_| strange(key));
    let mut parts = vec![];
    visit(node, &mut |part| parts.push(part));
    let interfaces = parts
        .iter()
        .filter(|part| part.text("IOObjectClass") == Some("IOUSBHostInterface"))
        .map(|part| interface(part))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = Seen {
        device: UsbDevice {
            plugged_in: number(node, "IORegistryEntryID")?,
            name: name.to_string(),
            vendor: short("idVendor")?,
            product: short("idProduct")?,
            serial: node.text("USB Serial Number").and_then(UsbSerial::new),
            location: location(node)?,
            // As the program System Information shows it
            socket: Some(format!("{:#010x}", location(node)?)),
            mounted: vec![],
            keeps_files: false,
            // Nobody has looked yet what macOS says of an ejected stick.
            is_empty: false,
            proof: None,
            machine: None,
        },
        class: number(node, "bDeviceClass")?,
        is_built_in: node.truth("Built-In") == Some(true)
            || node.text("non-removable") == Some("yes"),
        is_network: parts.iter().any(|part| {
            let class = part.text("IOObjectClass").unwrap_or("");
            class.contains("Ethernet") || class.contains("Network") || class.contains("80211")
        }),
        interfaces,
    };
    check(&seen)?;
    seen.device.proof = proof(&seen.interfaces);

    let mut interfaces = seen.interfaces.iter();
    seen.device.keeps_files = interfaces.any(|interface| interface.class == STORAGE);
    for disk in parts.iter().filter_map(|part| whole_disk(part)) {
        let disks = disks.as_ref().map_err(Clone::clone)?;
        if let Some(refused) = disks.refused.iter().find(|refused| refused.name == disk) {
            return Err(format!("no machine gets the disk in it: {}", refused.why));
        }
        let known = disks.offered.iter().find(|known| known.name == disk);
        let known = known.ok_or("nobody knows the disk in it")?;
        seen.device.mounted.extend(known.mounted.iter().cloned());
    }
    // An empty reader for cards has none.
    let has_media = parts.iter().any(|part| {
        part.text("BSD Name")
            .is_some_and(|name| name.starts_with("disk"))
    });
    if has_media && !seen.device.keeps_files {
        return Err(strange("disk"));
    }
    Ok(seen.device)
}

fn whole_disk(part: &Value) -> Option<&str> {
    let is_whole = part.truth("Whole") == Some(true);
    part.text("BSD Name").filter(|_| is_whole)
}

fn interface(node: &Value) -> Result<Interface, String> {
    let class = number(node, "bInterfaceClass")?;
    let mut uses = vec![];
    if class == HID {
        visit(node, &mut |part| {
            if let Some(Value::List(pairs)) = part.get("DeviceUsagePairs") {
                uses.extend(pairs.iter().map(|pair| {
                    let of = |key| pair.number(key);
                    Some((of("DeviceUsagePage")?, of("DeviceUsage")?))
                }));
            }
        });
    }
    Ok(Interface {
        class,
        sub_class: number(node, "bInterfaceSubClass")?,
        // Only those for people need it.
        protocol: node.number("bInterfaceProtocol").unwrap_or(u64::MAX),
        uses,
    })
}

#[cfg(target_os = "macos")]
pub mod system {
    use super::*;
    use crate::{Library, real_disks::plist};
    use std::process::Command;

    pub fn list(library: &Library) -> Result<UsbDevices, String> {
        // First, because a disk may appear a moment after its device.
        let tree = tree()?;
        Ok(sort_tree(&tree, &library.real_disks()))
    }

    fn tree() -> Result<Value, String> {
        // With its path, so that no other program can take its place
        let mut command = Command::new("/usr/sbin/ioreg");
        let output = command.args(["-a", "-r", "-l", "-c", "IOUSBHostDevice"]);
        let output = output.output();
        let output = output.map_err(|error| format!("cannot ask for USB devices: {error}"))?;
        // Names are in it that anybody can give to a device.
        let text = String::from_utf8_lossy(&output.stdout);
        if output.status.success() && text.trim().is_empty() {
            return Ok(Value::List(vec![]));
        }
        plist::parse(&text)
            .filter(|_| output.status.success())
            .ok_or_else(|| "the list of USB devices cannot be read".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real_disks::{RealDisk, Refused};
    use std::collections::BTreeMap;
    use vblub_usb::{APPLE, HUB, SOUND, VIDEO, WIRELESS};

    fn text(text: &str) -> Value {
        Value::Text(text.into())
    }

    fn node(class: &str, more: &[(&str, Value)], children: Vec<Value>) -> Value {
        let more = more.iter().cloned();
        let more = more.map(|(key, value)| (key.to_string(), value));
        let mut values: BTreeMap<_, _> = more.collect();
        values.insert("IOObjectClass".into(), text(class));
        values.insert("IORegistryEntryChildren".into(), Value::List(children));
        Value::Dictionary(values)
    }

    /// A device with this name, with other things than usual
    fn device(name: &str, more: &[(&str, Value)], children: Vec<Value>) -> Value {
        let mut values = vec![
            ("IORegistryEntryID", Value::Number(77)),
            ("idVendor", Value::Number(0x1209)),
            ("idProduct", Value::Number(9)),
            ("locationID", Value::Number(0x1410_0000)),
            ("bDeviceClass", Value::Number(0)),
            ("USB Product Name", text(name)),
        ];
        values.extend_from_slice(more);
        node("IOUSBHostDevice", &values, children)
    }

    fn interface(class: u64, sub: u64, protocol: u64, children: Vec<Value>) -> Value {
        let numbers = [
            ("bInterfaceClass", Value::Number(class)),
            ("bInterfaceSubClass", Value::Number(sub)),
            ("bInterfaceProtocol", Value::Number(protocol)),
        ];
        node("IOUSBHostInterface", &numbers, children)
    }

    fn input(page: u64, usage: u64) -> Value {
        let pair = [
            ("DeviceUsagePage".to_string(), Value::Number(page)),
            ("DeviceUsage".to_string(), Value::Number(usage)),
        ];
        let pairs = Value::List(vec![Value::Dictionary(pair.into())]);
        let driver = node("AppleUserHIDDevice", &[("DeviceUsagePairs", pairs)], vec![]);
        interface(HID, 0, 0, vec![driver])
    }

    fn stick(disk: &str) -> Value {
        let media = [("BSD Name", text(disk)), ("Whole", Value::Truth(true))];
        let media = node("IOMedia", &media, vec![]);
        interface(STORAGE, 6, 80, vec![media])
    }

    fn disks() -> Result<RealDisks, String> {
        let known = RealDisk {
            name: "disk4".into(),
            plugged_in: 1,
            device: (1, 4),
            model: "Stick".into(),
            serial: None,
            size: 512,
            bus: "USB",
            partitions: vec![],
            mounted: vec!["/Volumes/A".into()],
        };
        let refused = Refused {
            name: "disk5".into(),
            model: "Disk".into(),
            why: "this computer started from it".into(),
        };
        Ok(RealDisks {
            offered: vec![known],
            refused: vec![refused],
        })
    }

    #[test]
    fn only_what_nobody_needs_is_offered() {
        let class = |class| [("bDeviceClass", Value::Number(class))];
        let network = node("IOEthernetInterface", &[("BSD Name", text("en7"))], vec![]);
        let behind = device("in the hub", &[], vec![interface(7, 1, 2, vec![])]);
        let port = node("AppleUSB20HubPort", &[], vec![behind]);
        let hub = vec![interface(HUB, 0, 0, vec![]), port];
        let fixed = [("non-removable", text("yes"))];
        let built_in = [("Built-In", Value::Truth(true))];
        let apple = [("idVendor", Value::Number(APPLE))];
        let printer = || vec![interface(7, 1, 2, vec![])];
        let tree = Value::List(vec![
            device("printer", &[], printer()),
            device("pad", &[], vec![input(1, 5)]),
            device("plug", &[], vec![input(0xff00, 1)]),
            device(
                "serial",
                &[],
                vec![interface(2, 2, 1, vec![]), interface(10, 0, 0, vec![])],
            ),
            device(
                "stick",
                &[("USB Serial Number", text("7A"))],
                vec![stick("disk4")],
            ),
            device("empty reader", &[], vec![interface(STORAGE, 6, 80, vec![])]),
            device("hub", &class(HUB), hub),
            device("no hub", &class(WIRELESS), printer()),
            device("no fixed", &fixed, printer()),
            device("no built-in", &built_in, printer()),
            device("no apple", &apple, printer()),
            device("no parts", &[], vec![]),
            device("no keyboard", &[], vec![interface(HID, 1, 1, vec![])]),
            device("no mouse", &[], vec![input(1, 2)]),
            device("no keypad", &[], vec![input(1, 7)]),
            device("no media keys", &[], vec![input(12, 1)]),
            device("no trackpad", &[], vec![input(13, 5)]),
            device("no receiver", &[], vec![input(0xff00, 1), input(1, 6)]),
            device("no unknown input", &[], vec![interface(HID, 0, 0, vec![])]),
            device(
                "no sound",
                &[],
                vec![interface(SOUND, 1, 0, vec![]), input(12, 1)],
            ),
            device("no camera", &[], vec![interface(VIDEO, 1, 0, vec![])]),
            device("no network", &[], vec![interface(2, 6, 0, vec![])]),
            device(
                "no own network",
                &[],
                vec![interface(255, 0, 0, vec![network])],
            ),
            device("no start disk", &[], vec![stick("disk5")]),
            device("no unknown disk", &[], vec![stick("disk6")]),
            device("no number", &[("idProduct", text("9"))], printer()),
        ]);
        let devices = sort_tree(&tree, &disks());
        let names = devices.offered.iter().map(|device| device.name.as_str());
        let expected = [
            "printer",
            "pad",
            "plug",
            "serial",
            "stick",
            "empty reader",
            "in the hub",
        ];
        assert_eq!(names.collect::<Vec<_>>(), expected);
        assert_eq!(devices.offered.len() + devices.refused.len(), 27);
        let mounted: Vec<_> = devices
            .offered
            .iter()
            .map(|one| one.mounted.len())
            .collect();
        assert_eq!(mounted, [0, 0, 0, 0, 1, 0, 0]);
        assert_eq!(devices.offered[4].serial, UsbSerial::new("7A"));
        assert_eq!(devices.offered[0].serial, None);

        // Without the list of disks, only those without any are left.
        let devices = sort_tree(&tree, &Err("nobody knows".into()));
        assert_eq!(devices.offered.len(), expected.len() - 1);
        let stick = devices.refused.iter().find(|device| device.name == "stick");
        assert_eq!(stick.unwrap().why, "nobody knows");
    }

    #[test]
    fn names_are_harmless() {
        let bad = device("a\u{1b}[2J\nb", &[], vec![]);
        let devices = sort_tree(&Value::List(vec![bad]), &disks());
        assert_eq!(devices.refused[0].name, "a?[2J?b");
        assert_eq!(devices.refused[0].location, Some(0x1410_0000));
        assert_eq!(
            sort_tree(&Value::Truth(true), &disks()),
            UsbDevices::default()
        );
    }
}
