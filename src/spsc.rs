use std::{
    cell::UnsafeCell,
    mem::MaybeUninit,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[cfg(test)]
mod tests;

struct Ring<T> {
    buffer: Box<[UnsafeCell<MaybeUninit<T>>]>,
    head: AtomicUsize,
    tail: AtomicUsize,
    mask: usize,
}

// SAFETY: exactly 1 producer and consumer exist and Acquire/Release synchronizes every slot's ownership transfer
unsafe impl<T: Send> Sync for Ring<T> {}

pub struct Producer<T> {
    ring: Arc<Ring<T>>,
}

pub struct Consumer<T> {
    ring: Arc<Ring<T>>,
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
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
        mask: capacity - 1,
    });

    (
        Producer {
            ring: Arc::clone(&ring),
        },
        Consumer { ring },
    )
}

impl<T> Producer<T> {
    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        let ring = &self.ring;

        let tail = ring.tail.load(Ordering::Relaxed);
        let head = ring.head.load(Ordering::Acquire);

        if tail.wrapping_sub(head) == ring.buffer.len() {
            return Err(value);
        }

        let slot = &ring.buffer[tail & ring.mask];

        // SAFETY: only producer writes to this slot as the acquired head guarantees availability
        unsafe {
            (*slot.get()).write(value);
        }

        ring.tail.store(tail.wrapping_add(1), Ordering::Release);

        Ok(())
    }
}

impl<T> Consumer<T> {
    pub fn try_pop(&mut self) -> Option<T> {
        let ring = &self.ring;

        let head = ring.head.load(Ordering::Relaxed);
        let tail = ring.tail.load(Ordering::Acquire);

        if head == tail {
            return None;
        }

        let slot = &ring.buffer[head & ring.mask];

        // SAFETY: the acquired tail guarantees that the producer has initialized the slot
        let value = unsafe { (*slot.get()).assume_init_read() };

        ring.head.store(head.wrapping_add(1), Ordering::Release);

        Some(value)
    }
}

impl<T> Drop for Ring<T> {
    fn drop(&mut self) {
        let mut head = *self.head.get_mut();
        let tail = *self.tail.get_mut();

        while head != tail {
            let slot = &mut self.buffer[head & self.mask];

            // SAFETY: unread slots between head and tail are initialized
            unsafe {
                slot.get_mut().assume_init_drop();
            }

            head = head.wrapping_add(1);
        }
    }
}
