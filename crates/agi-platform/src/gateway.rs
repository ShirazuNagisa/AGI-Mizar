//! The IPv4 default gateway, without starting a console program.
//!
//! Windows used to learn this by running `route print -4`. That binary is a
//! console program, and the window process is a Windows-subsystem program with
//! no console of its own, so every call was given a new console. When Windows
//! Terminal is the default terminal, that console is a window and it takes the
//! foreground — once every ten minutes while port mapping is being retried.
//! The IP Helper table is the same information and creates no process.

#[cfg(any(windows, test))]
use std::net::Ipv4Addr;

/// One IPv4 route, reduced to the fields that choose a default gateway.
///
/// `metric` is the effective metric: on Windows that is the interface metric
/// plus the route's own offset, which is the number `route print` shows.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ipv4Route {
    destination: Ipv4Addr,
    prefix_length: u8,
    next_hop: Ipv4Addr,
    metric: u32,
}

/// The next hop of the default route.
///
/// A default route is destination `0.0.0.0` with prefix length 0. An on-link
/// row has next hop `0.0.0.0` and is not a gateway. When several default routes
/// exist, the lowest metric is the one Windows would use; a tie keeps the
/// first row.
#[cfg(any(windows, test))]
fn ipv4_default_gateway(routes: &[Ipv4Route]) -> Option<Ipv4Addr> {
    routes
        .iter()
        .filter(|route| route.destination.is_unspecified() && route.prefix_length == 0)
        .filter(|route| !route.next_hop.is_unspecified())
        .min_by_key(|route| route.metric)
        .map(|route| route.next_hop)
}

/// The default IPv4 gateway, read from the IP Helper forward table.
#[cfg(windows)]
pub fn default_ipv4_gateway() -> Option<Ipv4Addr> {
    let metrics = interface_metrics();
    let routes = forward_routes(&metrics)?;
    ipv4_default_gateway(&routes)
}

/// `GetIpForwardTable2` for `AF_INET`, freed on drop of the returned pointer.
#[cfg(windows)]
fn forward_routes(interface_metrics: &[(u32, u32)]) -> Option<Vec<Ipv4Route>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetIpForwardTable2, MIB_IPFORWARD_TABLE2,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let mut raw = std::ptr::null_mut();
    // SAFETY: `raw` is a caller-owned out pointer. On success the API allocates
    // one table and writes its address here; on failure it leaves the pointer
    // null and allocates nothing.
    let status = unsafe { GetIpForwardTable2(AF_INET, &mut raw) };
    let table = OwnedTable::from_success::<MIB_IPFORWARD_TABLE2>(status, raw)?;
    // SAFETY: `table` came from `GetIpForwardTable2` and has not been freed.
    // `Table` is a flexible array of `NumEntries` rows; the declared length 1
    // is the header, and the allocation covers the rest.
    let rows = unsafe {
        let table = &*table.as_ptr::<MIB_IPFORWARD_TABLE2>();
        std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize)
    };
    let routes = rows
        .iter()
        .filter(|row| row.Loopback == 0)
        .filter_map(|row| route_from_row(row, interface_metrics))
        .collect();
    Some(routes)
}

/// Interface index → interface metric, from `GetIpInterfaceTable`.
///
/// An empty list means the call failed. Callers then use the route offset
/// alone, which still names a gateway.
#[cfg(windows)]
fn interface_metrics() -> Vec<(u32, u32)> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetIpInterfaceTable, MIB_IPINTERFACE_TABLE,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let mut raw = std::ptr::null_mut();
    // SAFETY: same contract as `GetIpForwardTable2`: one allocation on success,
    // a null pointer on failure.
    let status = unsafe { GetIpInterfaceTable(AF_INET, &mut raw) };
    let Some(table) = OwnedTable::from_success::<MIB_IPINTERFACE_TABLE>(status, raw) else {
        return Vec::new();
    };
    // SAFETY: `table` came from `GetIpInterfaceTable` and has not been freed.
    // `Table` is a flexible array of `NumEntries` rows.
    let rows = unsafe {
        let table = &*table.as_ptr::<MIB_IPINTERFACE_TABLE>();
        std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize)
    };
    rows.iter()
        .map(|row| (row.InterfaceIndex, row.Metric))
        .collect()
}

#[cfg(windows)]
fn route_from_row(
    row: &windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2,
    interface_metrics: &[(u32, u32)],
) -> Option<Ipv4Route> {
    let destination = ipv4_of(&row.DestinationPrefix.Prefix)?;
    let next_hop = ipv4_of(&row.NextHop)?;
    let interface_metric = interface_metrics
        .iter()
        .find(|(index, _)| *index == row.InterfaceIndex)
        .map(|(_, metric)| *metric)
        .unwrap_or(0);
    Some(Ipv4Route {
        destination,
        prefix_length: row.DestinationPrefix.PrefixLength,
        next_hop,
        metric: row.Metric.saturating_add(interface_metric),
    })
}

/// The IPv4 address inside a `SOCKADDR_INET`, when that is the active member.
#[cfg(windows)]
fn ipv4_of(address: &windows_sys::Win32::Networking::WinSock::SOCKADDR_INET) -> Option<Ipv4Addr> {
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    // SAFETY: `si_family` is the first field of every member of the union, so
    // reading it does not depend on which member is active.
    let family = unsafe { address.si_family };
    if family != AF_INET {
        return None;
    }
    // SAFETY: `AF_INET` means the active member is `Ipv4`. `s_b1`..`s_b4` are
    // the address in network order, which is the order `Ipv4Addr::new` takes.
    let bytes = unsafe { address.Ipv4.sin_addr.S_un.S_un_b };
    Some(Ipv4Addr::new(
        bytes.s_b1, bytes.s_b2, bytes.s_b3, bytes.s_b4,
    ))
}

/// A MIB table allocated by IP Helper. Drop frees it.
#[cfg(windows)]
struct OwnedTable(*mut core::ffi::c_void);

#[cfg(windows)]
impl OwnedTable {
    /// `status == NO_ERROR` and a non-null pointer, or nothing.
    fn from_success<T>(status: u32, table: *mut T) -> Option<Self> {
        use windows_sys::Win32::Foundation::NO_ERROR;

        if status != NO_ERROR || table.is_null() {
            return None;
        }
        Some(Self(table.cast()))
    }

    fn as_ptr<T>(&self) -> *const T {
        self.0.cast()
    }
}

#[cfg(windows)]
impl Drop for OwnedTable {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows_sys::Win32::NetworkManagement::IpHelper::FreeMibTable(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(destination: [u8; 4], prefix: u8, next_hop: [u8; 4], metric: u32) -> Ipv4Route {
        Ipv4Route {
            destination: Ipv4Addr::new(
                destination[0],
                destination[1],
                destination[2],
                destination[3],
            ),
            prefix_length: prefix,
            next_hop: Ipv4Addr::new(next_hop[0], next_hop[1], next_hop[2], next_hop[3]),
            metric,
        }
    }

    #[test]
    fn the_lowest_metric_default_route_is_the_gateway() {
        let routes = [
            route([192, 168, 1, 0], 24, [0, 0, 0, 0], 10),
            route([0, 0, 0, 0], 0, [192, 168, 1, 1], 50),
            route([0, 0, 0, 0], 0, [10, 0, 0, 1], 25),
            route([0, 0, 0, 0], 0, [0, 0, 0, 0], 1),
        ];
        assert_eq!(
            ipv4_default_gateway(&routes),
            Some(Ipv4Addr::new(10, 0, 0, 1))
        );
    }

    #[test]
    fn a_metric_tie_keeps_the_first_default_route() {
        let routes = [
            route([0, 0, 0, 0], 0, [192, 168, 0, 1], 20),
            route([0, 0, 0, 0], 0, [10, 1, 0, 1], 20),
        ];
        assert_eq!(
            ipv4_default_gateway(&routes),
            Some(Ipv4Addr::new(192, 168, 0, 1))
        );
    }

    #[test]
    fn no_default_route_yields_nothing() {
        let routes = [route([127, 0, 0, 0], 8, [0, 0, 0, 0], 1)];
        assert_eq!(ipv4_default_gateway(&routes), None);
        assert_eq!(ipv4_default_gateway(&[]), None);
    }
}
