// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a firmware links: each entry point uses one part of the crates, over an extern flash of
//! 2 KB pages and 2-byte words. `measure.py` adds up the code.

#![no_std]

use core::pin::pin;
use core::task::{Context, Poll, Waker};

use embedded_storage_async::nor_flash::{ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash};
use flashflip::asynch::PagePair;
use flashflip::log::ChangeLog;
use flashflip::record::{self, Kind};
use flashflip::settings::Settings;
use flashflip::{Key, Page, State};
use flashflip_embedded_storage::Pages;

unsafe extern "C" {
    fn flash_read(offset: u32, bytes: *mut u8, len: usize) -> i32;
    fn flash_write(offset: u32, bytes: *const u8, len: usize) -> i32;
    fn flash_erase(from: u32, to: u32) -> i32;
}

#[derive(Debug)]
pub struct E;

impl NorFlashError for E {
    fn kind(&self) -> NorFlashErrorKind {
        NorFlashErrorKind::Other
    }
}

pub struct F;

impl ErrorType for F {
    type Error = E;
}

impl ReadNorFlash for F {
    const READ_SIZE: usize = 1;
    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), E> {
        if unsafe { flash_read(offset, bytes.as_mut_ptr(), bytes.len()) } == 0 { Ok(()) } else { Err(E) }
    }
    fn capacity(&self) -> usize {
        8192
    }
}

impl NorFlash for F {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = 2048;
    async fn erase(&mut self, from: u32, to: u32) -> Result<(), E> {
        if unsafe { flash_erase(from, to) } == 0 { Ok(()) } else { Err(E) }
    }
    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), E> {
        if unsafe { flash_write(offset, bytes.as_ptr(), bytes.len()) } == 0 { Ok(()) } else { Err(E) }
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

static mut BUF: [u8; 64] = [0; 64];

/// The record format: one record encoded, written and read back.
#[unsafe(no_mangle)]
pub extern "C" fn size_record(data: *const u8, len: usize) -> i32 {
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
    let data = unsafe { core::slice::from_raw_parts(data, len) };
    let Ok(mut pages) = Pages::new_async(F, [0, 4096]) else { return -1 };
    let Ok(n) = record::encode(Kind::Data, Key(1), 2, data, 2, buf) else { return -2 };
    if block_on(pages.write(Page::A, 0, &buf[..n])).is_err() || block_on(pages.read(Page::A, 0, &mut buf[..n])).is_err() {
        return -3;
    }
    record::check(&buf[..n]).map_or(-4, |(h, _)| i32::from(h.seq))
}

static mut LOG: Option<ChangeLog<Pages<F>, 32>> = None;

/// The change log, async: opened, appended to, and its newest records read back.
#[unsafe(no_mangle)]
pub extern "C" fn size_log_open() -> i32 {
    let Ok(pages) = Pages::new_async(F, [0, 4096]) else { return -1 };
    let log = block_on(ChangeLog::open_async(pages));
    unsafe { *core::ptr::addr_of_mut!(LOG) = Some(log) };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn size_log_append(data: *const u8, len: usize) -> i32 {
    let data = unsafe { core::slice::from_raw_parts(data, len) };
    match unsafe { (*core::ptr::addr_of_mut!(LOG)).as_mut() } {
        Some(log) => block_on(log.append_async(data)).map_or(-1, |()| 0),
        None => -2,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn size_log_newest(out: *mut u8, len: usize) -> i32 {
    let out = unsafe { core::slice::from_raw_parts_mut(out, len) };
    match unsafe { (*core::ptr::addr_of_mut!(LOG)).as_mut() } {
        Some(log) => block_on(log.read_newest_async(0, out)).count() as i32,
        None => -2,
    }
}

/// A firmware's settings: four `u32`s, keys 1 to 4.
#[derive(Default)]
pub struct Four([Option<u32>; 4]);

impl State for Four {
    fn apply(&mut self, key: Key, value: Option<&[u8]>) {
        if let Some(slot) = usize::from(key.0).checked_sub(1).and_then(|i| self.0.get_mut(i)) {
            *slot = value.and_then(|v| v.try_into().ok()).map(u32::from_le_bytes);
        }
    }

    fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        (1..=4).filter(|k| self.0[usize::from(*k) - 1].is_some()).map(Key)
    }

    fn value(&self, key: Key, buf: &mut [u8]) -> Option<usize> {
        let value = self.0.get(usize::from(key.0).checked_sub(1)?)?.as_ref()?;
        buf.get_mut(..4)?.copy_from_slice(&value.to_le_bytes());
        Some(4)
    }
}

static mut SETTINGS: Option<Settings<Pages<F>, Four, 32>> = None;

/// Settings, async: opened, a value set and removed, and compacted.
#[unsafe(no_mangle)]
pub extern "C" fn size_settings_open() -> i32 {
    let Ok(pages) = Pages::new_async(F, [0, 4096]) else { return -1 };
    let settings = block_on(Settings::open_async(pages, Four::default()));
    unsafe { *core::ptr::addr_of_mut!(SETTINGS) = Some(settings) };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn size_settings_set(key: u16, value: u32) -> i32 {
    match unsafe { (*core::ptr::addr_of_mut!(SETTINGS)).as_mut() } {
        Some(settings) => block_on(settings.set_async(Key(key), &value.to_le_bytes())).map_or(-1, |()| 0),
        None => -2,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn size_settings_remove(key: u16) -> i32 {
    match unsafe { (*core::ptr::addr_of_mut!(SETTINGS)).as_mut() } {
        Some(settings) => block_on(settings.remove_async(Key(key))).map_or(-1, |()| 0),
        None => -2,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn size_settings_compact() -> i32 {
    match unsafe { (*core::ptr::addr_of_mut!(SETTINGS)).as_mut() } {
        Some(settings) if settings.unread() => -3,
        Some(settings) => block_on(settings.compact_async()).map_or(-1, |()| 0),
        None => -2,
    }
}
