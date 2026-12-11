use std::mem::MaybeUninit;

#[cfg(not(all(test, feature = "loom")))]
use std::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[cfg(all(test, feature = "loom"))]
use loom::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[cfg(all(test, not(feature = "loom")))]
mod tests;

#[cfg(all(test, feature = "loom"))]
mod loom_tests;

#[cfg(not(all(test, feature = "loom")))]
trait CellAccess<T> {
    fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R;
    fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R;
}

#[cfg(not(all(test, feature = "loom")))]
impl<T> CellAccess<T> for UnsafeCell<T> {
    #[inline]
    fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
        f(self.get())
    }

    #[inline]
    fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
        f(self.get())
    }
}

#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

struct Ring<T> {
    buffer: Box<[UnsafeCell<MaybeUninit<T>>]>,
    head: CachePadded<AtomicUsize>,
    tail: CachePadded<AtomicUsize>,
    mask: usize,
}

// SAFETY: exactly 1 producer and consumer exist and Acquire/Release synchronizes every slot's ownership transfer
unsafe impl<T: Send> Sync for Ring<T> {}

pub struct Producer<T> {
    ring: Arc<Ring<T>>,
    cached_head: usize,
}

pub struct Consumer<T> {
    ring: Arc<Ring<T>>,
    cached_tail: usize,
}

pub fn channel<T>(capacity: usize) -> (Producer<T>, Consumer<T>) {
    assert!(capacity.is_power_of_two());
    assert!(capacity <= isize::MAX as usize);

    let buffer = (0..capacity)
        .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
        .collect::<Vec<_>>()
        .into_boxed_slice();

    let ring = Arc::new(Ring {
        buffer,
        head: CachePadded(AtomicUsize::new(0)),
        tail: CachePadded(AtomicUsize::new(0)),
        mask: capacity - 1,
    });

    (
        Producer {
            ring: Arc::clone(&ring),
            cached_head: 0,
        },
        Consumer {
            ring,
            cached_tail: 0,
        },
    )
}

impl<T> Producer<T> {
    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        let ring = &self.ring;

        let tail = ring.tail.load(Ordering::Relaxed);

        if tail.wrapping_sub(self.cached_head) == ring.buffer.iter().len() {
            self.cached_head = ring.head.load(Ordering::Acquire);

            if tail.wrapping_sub(self.cached_head) == ring.buffer.len() {
                return Err(value);
            }
        }

        let slot = &ring.buffer[tail & ring.mask];

        // SAFETY: only producer writes to this slot as the acquired head guarantees availability
        slot.with_mut(|ptr| unsafe {
            (*ptr).write(value);
        });

        ring.tail.store(tail.wrapping_add(1), Ordering::Release);

        Ok(())
    }
}

impl<T> Consumer<T> {
    pub fn try_pop(&mut self) -> Option<T> {
        let ring = &self.ring;

        let head = ring.head.load(Ordering::Relaxed);

        if head == self.cached_tail {
            self.cached_tail = ring.tail.load(Ordering::Acquire);

            if head == self.cached_tail {
                return None;
            }
        }

        let slot = &ring.buffer[head & ring.mask];

        // SAFETY: the acquired tail guarantees that the producer has initialized the slot
        let value = slot.with(|ptr| unsafe { (*ptr).assume_init_read() });

        ring.head.store(head.wrapping_add(1), Ordering::Release);

        Some(value)
    }
}

impl<T> Drop for Ring<T> {
    fn drop(&mut self) {
        let mut head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Relaxed);

        while head != tail {
            let slot = &mut self.buffer[head & self.mask];

            // SAFETY: unread slots between head and tail are initialized
            slot.with_mut(|ptr| unsafe {
                (*ptr).assume_init_drop();
            });

            head = head.wrapping_add(1);
        }
    }
}
