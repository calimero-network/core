//! Host calls pay their fuel where they happen (`calimero_app_host`'s fuel table).
//!
//! Every host function that does work is linked through a wrapper that holds the store: it
//! takes [`FUEL_HOST_CALL`] out of the run's fuel before the call looks at anything, runs
//! it, then takes what the host core says the call owes (`HostCore::take_host_fuel`: the
//! bytes it was handed, its results). Stream writes and reads pay per byte here. A run whose
//! fuel cannot pay ends `Trap::OutOfFuel` at that call, as a guest that runs out of its own
//! fuel does, so the guest never runs on fuel its host calls already owe. A charge that runs
//! out wins over the call's own refusal: a denied call that could pay is `HostDenied`.
//!
//! The wrappers shadow the plain functions `bindgen!` linked (`Linker::allow_shadowing`);
//! resource drops stay plain, and what they owe is paid at the next call or at the end.
//!
//! Spec: [What host work costs](https://calimero-network.github.io/core/protocol/limits/#what-host-work-costs).

use calimero_app_host::{FUEL_HOST_CALL, FUEL_PER_BYTE};
use wasmtime::component::{Linker, LinkerInstance, Resource, ResourceTable, ResourceType};
use wasmtime::{StoreContextMut, Trap};
use wasmtime_wasi::p2::bindings::sockets::network::IpAddressFamily;
use wasmtime_wasi::p2::bindings::sync::io::{poll, streams};
use wasmtime_wasi::p2::bindings::sync::sockets::udp_create_socket;
use wasmtime_wasi::p2::{DynInputStream, DynOutputStream, DynPollable, StreamResult};
use wasmtime_wasi::sockets::WasiSocketsView as _;

use crate::errors::denied;
use crate::store::StoreData;
use crate::World;

/// Takes `fuel` out of the run's fuel, or ends the run out of fuel when it cannot pay.
pub(crate) fn pay(store: &mut Ctx<'_>, fuel: u64) -> wasmtime::Result<()> {
    if fuel == 0 {
        return Ok(());
    }
    let left = store.get_fuel()?;
    if fuel > left {
        store.set_fuel(0)?;
        return Err(wasmtime::Error::new(Trap::OutOfFuel));
    }
    store.set_fuel(left - fuel)
}

/// Starts a host call: refused once an attempt's time is up, then the base fuel.
pub(crate) fn begin(store: &mut Ctx<'_>) -> wasmtime::Result<()> {
    store.data().host.begin_call().map_err(denied)?;
    pay(store, FUEL_HOST_CALL)
}

/// Pays what the host core says the run's calls owe.
pub(crate) fn settle(store: &mut Ctx<'_>) -> wasmtime::Result<()> {
    let owed = store.data_mut().host.take_host_fuel();
    pay(store, owed)
}

/// The fuel `n` bytes cost.
fn per_byte(n: u64) -> u64 {
    n.saturating_mul(FUEL_PER_BYTE)
}

/// Links `$name` on `$inst` as a call of `$body` that pays the base before and what the host
/// core says it owes after. `-> ()` for a function with no result.
macro_rules! charged {
    ($inst:ident, $name:literal, |$d:ident $(, $a:ident : $t:ty)*| -> () $body:expr) => {
        $inst.func_wrap(
            $name,
            |mut store: ::wasmtime::StoreContextMut<'_, $crate::store::StoreData>, ($($a,)*): ($($t,)*)| -> ::wasmtime::Result<()> {
                $crate::fuel::begin(&mut store)?;
                let out = {
                    let $d = store.data_mut();
                    $body
                };
                $crate::fuel::settle(&mut store)?;
                out
            },
        )?;
    };
    ($inst:ident, $name:literal, |$d:ident $(, $a:ident : $t:ty)*| $body:expr) => {
        $inst.func_wrap(
            $name,
            |mut store: ::wasmtime::StoreContextMut<'_, $crate::store::StoreData>, ($($a,)*): ($($t,)*)| {
                $crate::fuel::begin(&mut store)?;
                let out = {
                    let $d = store.data_mut();
                    $body
                };
                $crate::fuel::settle(&mut store)?;
                Ok((out?,))
            },
        )?;
    };
}
pub(crate) use charged;

/// The `calimero:app` instance `interface` at this build's version.
pub(crate) fn calimero<'a>(
    linker: &'a mut Linker<StoreData>,
    interface: &str,
) -> wasmtime::Result<LinkerInstance<'a, StoreData>> {
    let version = calimero_app_wit::WORLD
        .rsplit_once('@')
        .map_or("", |(_, v)| v);
    linker.instance(&format!("calimero:app/{interface}@{version}"))
}

/// Shadows every host function that does work with its charged version.
pub(crate) fn charge_calls(linker: &mut Linker<StoreData>, world: World) -> wasmtime::Result<()> {
    match world {
        World::App => crate::bindings::charge_calls(linker)?,
        World::Compute => crate::compute::charge_calls(linker)?,
    }
    crate::bindings::charge_files(linker)?;
    charge_wasi(linker)?;
    keep_attempts_from_waiting(linker)
}

/// WASI: randomness through the host core, and stream writes and reads per byte (stdout and
/// stderr, also once the log is full and the bytes are dropped, and `wasi:http` bodies).
fn charge_wasi(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    use wasmtime_wasi::p2::bindings::random::{insecure_seed, random};
    {
        let mut i = linker.instance("wasi:random/random@0.2.12")?;
        charged!(i, "get-random-bytes", |d, len: u64| {
            random::Host::get_random_bytes(d, len)
        });
        charged!(i, "get-random-u64", |d| random::Host::get_random_u64(d));
    }
    {
        let mut i = linker.instance("wasi:random/insecure-seed@0.2.12")?;
        charged!(i, "insecure-seed", |d| insecure_seed::Host::insecure_seed(
            d
        ));
    }
    // A write pays for the bytes it is handed before it looks at them; a read pays its
    // base first and then for the bytes it returns.
    let mut i = linker.instance("wasi:io/streams@0.2.12")?;
    i.func_wrap(
        "[method]output-stream.write",
        |mut s: Ctx<'_>, (this, contents): (Resource<DynOutputStream>, Vec<u8>)| {
            let fuel = per_byte(contents.len() as u64);
            write(&mut s, fuel, |t| {
                streams::HostOutputStream::write(t, this, contents)
            })
        },
    )?;
    i.func_wrap(
        "[method]output-stream.blocking-write-and-flush",
        |mut s: Ctx<'_>, (this, contents): (Resource<DynOutputStream>, Vec<u8>)| {
            let fuel = per_byte(contents.len() as u64);
            write(&mut s, fuel, |t| {
                streams::HostOutputStream::blocking_write_and_flush(t, this, contents)
            })
        },
    )?;
    i.func_wrap(
        "[method]output-stream.write-zeroes",
        |mut s: Ctx<'_>, (this, len): (Resource<DynOutputStream>, u64)| {
            write(&mut s, per_byte(len), |t| {
                streams::HostOutputStream::write_zeroes(t, this, len)
            })
        },
    )?;
    i.func_wrap(
        "[method]output-stream.blocking-write-zeroes-and-flush",
        |mut s: Ctx<'_>, (this, len): (Resource<DynOutputStream>, u64)| {
            write(&mut s, per_byte(len), |t| {
                streams::HostOutputStream::blocking_write_zeroes_and_flush(t, this, len)
            })
        },
    )?;
    i.func_wrap(
        "[method]output-stream.splice",
        |mut s: Ctx<'_>,
         (this, src, len): (Resource<DynOutputStream>, Resource<DynInputStream>, u64)| {
            write(&mut s, per_byte(len), |t| {
                streams::HostOutputStream::splice(t, this, src, len)
            })
        },
    )?;
    i.func_wrap(
        "[method]output-stream.blocking-splice",
        |mut s: Ctx<'_>,
         (this, src, len): (Resource<DynOutputStream>, Resource<DynInputStream>, u64)| {
            write(&mut s, per_byte(len), |t| {
                streams::HostOutputStream::blocking_splice(t, this, src, len)
            })
        },
    )?;
    i.func_wrap(
        "[method]input-stream.read",
        |mut s: Ctx<'_>, (this, len): (Resource<DynInputStream>, u64)| {
            read(&mut s, |t| streams::HostInputStream::read(t, this, len))
        },
    )?;
    i.func_wrap(
        "[method]input-stream.blocking-read",
        |mut s: Ctx<'_>, (this, len): (Resource<DynInputStream>, u64)| {
            read(&mut s, |t| {
                streams::HostInputStream::blocking_read(t, this, len)
            })
        },
    )?;
    Ok(())
}

/// The other WASI calls wasmtime-wasi waits on the runtime for, which panics on an async worker:
/// each ends an attempt first, and dropping a stream no longer waits.
fn keep_attempts_from_waiting(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    {
        let mut i = linker.instance("wasi:io/poll@0.2.12")?;
        i.func_wrap(
            "poll",
            |mut s: Ctx<'_>, (pollables,): (Vec<Resource<DynPollable>>,)| {
                Ok((poll::Host::poll(waiting(&mut s)?, pollables)?,))
            },
        )?;
        i.func_wrap(
            "[method]pollable.ready",
            |mut s: Ctx<'_>, (this,): (Resource<DynPollable>,)| {
                Ok((poll::HostPollable::ready(waiting(&mut s)?, this)?,))
            },
        )?;
        i.func_wrap(
            "[method]pollable.block",
            |mut s: Ctx<'_>, (this,): (Resource<DynPollable>,)| {
                poll::HostPollable::block(waiting(&mut s)?, this)
            },
        )?;
    }
    {
        let mut i = linker.instance("wasi:sockets/udp-create-socket@0.2.12")?;
        i.func_wrap(
            "create-udp-socket",
            |mut s: Ctx<'_>, (family,): (IpAddressFamily,)| {
                waiting(&mut s)?;
                let made =
                    udp_create_socket::Host::create_udp_socket(&mut s.data_mut().sockets(), family);
                Ok((match made {
                    Ok(socket) => Ok(socket),
                    Err(e) => Err(e.downcast()?),
                },))
            },
        )?;
    }
    let mut i = linker.instance("wasi:io/streams@0.2.12")?;
    i.func_wrap(
        "[method]output-stream.blocking-flush",
        |mut s: Ctx<'_>, (this,): (Resource<DynOutputStream>,)| {
            let table = waiting(&mut s)?;
            let result = streams::HostOutputStream::blocking_flush(table, this);
            Ok((stream(table, result)?,))
        },
    )?;
    i.func_wrap(
        "[method]input-stream.blocking-skip",
        |mut s: Ctx<'_>, (this, len): (Resource<DynInputStream>, u64)| {
            let table = waiting(&mut s)?;
            let result = streams::HostInputStream::blocking_skip(table, this, len);
            Ok((stream(table, result)?,))
        },
    )?;
    // No stream a run holds has work to cancel, which is all wasmtime-wasi's drop waits for.
    i.resource(
        "output-stream",
        ResourceType::host::<DynOutputStream>(),
        |mut s, rep| {
            let stream = Resource::<DynOutputStream>::new_own(rep);
            let _dropped = s.data_mut().table.delete(stream)?;
            Ok(())
        },
    )?;
    i.resource(
        "input-stream",
        ResourceType::host::<DynInputStream>(),
        |mut s, rep| {
            let stream = Resource::<DynInputStream>::new_own(rep);
            let _dropped = s.data_mut().table.delete(stream)?;
            Ok(())
        },
    )
}

/// The resource table for a call that waits on the runtime, which ends an attempt.
fn waiting<'a>(store: &'a mut Ctx<'_>) -> wasmtime::Result<&'a mut ResourceTable> {
    let data = store.data_mut();
    data.host.begin_heavy_call().map_err(denied)?;
    Ok(&mut data.table)
}

/// The store a linked host function is handed.
type Ctx<'a> = StoreContextMut<'a, StoreData>;

/// What a stream method returns to the guest.
type StreamAnswer<T> = wasmtime::Result<(Result<T, streams::StreamError>,)>;

/// A stream write: pays the base and `bytes_fuel` before it runs `call`.
fn write<T>(
    store: &mut Ctx<'_>,
    bytes_fuel: u64,
    call: impl FnOnce(&mut ResourceTable) -> StreamResult<T>,
) -> StreamAnswer<T> {
    // Its blocking forms wait on the runtime, which an async worker refuses with a panic.
    store.data().host.begin_heavy_call().map_err(denied)?;
    pay(store, FUEL_HOST_CALL.saturating_add(bytes_fuel))?;
    let table = &mut store.data_mut().table;
    let result = call(table);
    Ok((stream(table, result)?,))
}

/// A stream read: pays the base before it runs `call`, then for the bytes it returned.
fn read(
    store: &mut Ctx<'_>,
    call: impl FnOnce(&mut ResourceTable) -> StreamResult<Vec<u8>>,
) -> StreamAnswer<Vec<u8>> {
    store.data().host.begin_heavy_call().map_err(denied)?;
    pay(store, FUEL_HOST_CALL)?;
    let result = call(&mut store.data_mut().table);
    pay(
        store,
        per_byte(result.as_ref().map_or(0, |b| b.len() as u64)),
    )?;
    Ok((stream(&mut store.data_mut().table, result)?,))
}

/// A stream call's answer as the guest sees it: the error in the WIT result, a trap as a trap.
fn stream<T>(
    table: &mut ResourceTable,
    result: StreamResult<T>,
) -> wasmtime::Result<Result<T, streams::StreamError>> {
    match result {
        Ok(v) => Ok(Ok(v)),
        Err(e) => Ok(Err(streams::Host::convert_stream_error(table, e)?)),
    }
}
