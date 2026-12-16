//! A candidate comes from the Thunderbolt hardware port, never a bridge
//! number alone. Both peers independently validate and bind their own end.
use socket2::{Domain, Socket, Type};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::num::NonZeroU32;
use std::time::Duration;

#[derive(Debug)]
pub struct Bridge {
    pub ip: Ipv4Addr,
    #[cfg(target_os = "macos")]
    device: String,
    index: NonZeroU32,
    mask: u32,
}

#[cfg(target_os = "macos")]
fn query(tool: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    use std::time::Instant;
    // A stalled optional query must not hold up an ordinary SSH transfer.
    let mut child = Command::new(tool)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if start.elapsed() > Duration::from_millis(750) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

#[cfg(any(target_os = "macos", test))]
fn permits(config: &str) -> bool {
    let mut port = false;
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "port" => port = value == "22",
            "addressfamily" if !matches!(value, "any" | "inet") => return false,
            "canonicalizehostname" if value != "false" => return false,
            "proxyjump" | "proxycommand" | "bindaddress" | "bindinterface" | "remotecommand" => {
                return false
            }
            _ => {}
        }
    }
    port
}

#[cfg(any(target_os = "macos", test))]
fn device(ports: &str) -> Option<&str> {
    let mut lines = ports.lines();
    lines.find(|s| s.trim() == "Hardware Port: Thunderbolt Bridge")?;
    let name = lines.next()?.trim().strip_prefix("Device: ")?;
    name.strip_prefix("bridge")?.parse::<u32>().ok()?;
    Some(name)
}

impl Bridge {
    #[cfg(target_os = "macos")]
    pub fn discover(host: Option<&str>) -> Option<Self> {
        if let Some(host) = host {
            let target = host.rsplit('@').next()?;
            if target.parse::<std::net::IpAddr>().is_ok()
                || !permits(&query("ssh", &["-G", "--", host])?)
            {
                return None;
            }
        }
        let ports = query("/usr/sbin/networksetup", &["-listallhardwareports"])?;
        let dev = device(&ports)?;
        let info = query("/sbin/ifconfig", &["-v", dev])?;
        if !info.lines().any(|l| l.trim() == "status: active") {
            return None;
        }
        let index = info
            .lines()
            .next()?
            .split_once(" index ")?
            .1
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        let mut inet = info
            .lines()
            .find_map(|l| l.trim().strip_prefix("inet "))?
            .split_whitespace();
        let ip = inet.next()?.parse().ok()?;
        if inet.next()? != "netmask" {
            return None;
        }
        let mask = u32::from_str_radix(inet.next()?.strip_prefix("0x")?, 16).ok()?;
        Some(Self {
            device: dev.into(),
            ip,
            index,
            mask,
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn discover(_: Option<&str>) -> Option<Self> {
        None
    }

    fn subnet(&self, peer: Ipv4Addr) -> bool {
        let local = u32::from(self.ip);
        let remote = u32::from(peer);
        let valid = |ip: Ipv4Addr| ip.is_link_local() || ip.is_private();
        valid(self.ip)
            && valid(peer)
            && local != remote
            && self.mask.leading_ones() >= 8
            && (!self.mask).wrapping_add(1).is_power_of_two()
            && (local ^ remote) & self.mask == 0
            && remote & !self.mask != 0
            && remote | self.mask != u32::MAX
    }
    pub fn reaches(&self, peer: Ipv4Addr) -> bool {
        if !self.subnet(peer) {
            return false;
        }
        #[cfg(target_os = "macos")]
        // Wi-Fi and other adapters can also have a 169.254/16 route.
        // Ask about the same interface that the data socket binds to.
        return query(
            "/sbin/route",
            &["-n", "get", "-ifscope", &self.device, &peer.to_string()],
        )
        .is_some_and(|s| {
            s.lines()
                .any(|l| l.trim().strip_prefix("interface: ") == Some(self.device.as_str()))
        });
        #[cfg(not(target_os = "macos"))]
        false
    }

    fn socket(&self) -> io::Result<Socket> {
        let s = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        s.bind_device_by_index_v4(Some(self.index))?;
        s.bind(&SocketAddr::from((self.ip, 0)).into())?;
        Ok(s)
    }
    pub fn listen(&self) -> io::Result<TcpListener> {
        let s = self.socket()?;
        s.listen(1)?;
        Ok(s.into())
    }
    pub fn connect(&self, addr: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
        let socket = self.socket()?;
        socket.connect_timeout(&addr.into(), timeout)?;
        let stream: TcpStream = socket.into();
        if stream.local_addr()?.ip() != self.ip || stream.peer_addr()? != addr {
            return Err(io::Error::other("unexpected Thunderbolt endpoints"));
        }
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_hardware_port_and_same_distinct_subnet() {
        assert_eq!(device("Hardware Port: Ethernet\nDevice: bridge0"), None);
        assert_eq!(
            device("Hardware Port: Thunderbolt Bridge\nDevice: bridge3"),
            Some("bridge3")
        );
        let bridge = Bridge {
            ip: "169.254.1.2".parse().unwrap(),
            mask: 0xffff0000,
            index: NonZeroU32::new(1).unwrap(),
            #[cfg(target_os = "macos")]
            device: "bridge3".into(),
        };
        assert!(bridge.subnet("169.254.3.4".parse().unwrap()));
        for addr in [
            "169.254.1.2",
            "169.254.255.255",
            "10.0.0.1",
            "127.0.0.1",
            "0.0.0.0",
        ] {
            assert!(!bridge.subnet(addr.parse().unwrap()));
        }
    }
    #[test]
    fn respect_explicit_ssh_routing() {
        assert!(permits(
            "port 22\naddressfamily any\ncanonicalizehostname false"
        ));
        for key in [
            "proxyjump gateway",
            "bindinterface en0",
            "bindaddress 10.0.0.1",
            "port 222",
            "addressfamily inet6",
            "proxycommand custom",
        ] {
            assert!(!permits(&format!("port 22\n{key}")));
        }
    }
}
