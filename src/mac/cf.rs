//! The few parts of Core Foundation that we need.

use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::marker::PhantomData;
use std::ptr::NonNull;

/// Any object, or none.
pub type CfRef = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(allocator: CfRef, text: *const c_char, encoding: u32) -> CfRef;
    fn CFRelease(object: CfRef);
    fn CFGetTypeID(object: CfRef) -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFDictionaryGetValue(dictionary: CfRef, key: CfRef) -> CfRef;
    fn CFArrayGetCount(array: CfRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
    fn CFNumberGetValue(number: CfRef, kind: isize, value: *mut c_void) -> u8;
}

/// An object that belongs to us and is given back at the end. macOS ends every
/// process that gives nothing back, so there is none of these without an object.
pub struct Owned(NonNull<c_void>);

impl Owned {
    /// # Safety
    ///
    /// `object` comes from a function with "Create" or "Copy" in its name, and
    /// nobody else releases it. If it is null, there was nothing.
    pub unsafe fn new(object: CfRef) -> Option<Self> {
        NonNull::new(object.cast_mut()).map(Owned)
    }

    pub fn text(text: &CStr) -> io::Result<Self> {
        const UTF8: u32 = 0x0800_0100;
        // SAFETY: a valid C string, which is copied.
        unsafe {
            Owned::new(CFStringCreateWithCString(
                std::ptr::null(),
                text.as_ptr(),
                UTF8,
            ))
        }
        .ok_or_else(|| io::Error::other("macOS could not make a text"))
    }

    pub fn as_ref(&self) -> CfRef {
        self.0.as_ptr()
    }

    pub fn borrow(&self) -> Object<'_> {
        Object(self.0, PhantomData)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: ours, and released only here.
        unsafe { CFRelease(self.as_ref()) };
    }
}

/// An object that belongs to another one, which has to be there as long.
/// Whatever is not of the expected kind counts as not there.
#[derive(Clone, Copy)]
pub struct Object<'a>(NonNull<c_void>, PhantomData<&'a Owned>);

impl<'a> Object<'a> {
    fn as_ref(self) -> CfRef {
        self.0.as_ptr()
    }

    fn is(self, kind: usize) -> bool {
        // SAFETY: a valid object.
        unsafe { CFGetTypeID(self.as_ref()) == kind }
    }

    fn part(self, object: CfRef) -> Option<Object<'a>> {
        NonNull::new(object.cast_mut()).map(|object| Object(object, PhantomData))
    }

    /// What a dictionary has under this name.
    pub fn get(self, name: &Owned) -> Option<Object<'a>> {
        // SAFETY: it is a dictionary, and all keys of ours are texts.
        unsafe {
            if !self.is(CFDictionaryGetTypeID()) {
                return None;
            }
            self.part(CFDictionaryGetValue(self.as_ref(), name.as_ref()))
        }
    }

    /// All that is in an array.
    pub fn all(self) -> Option<impl Iterator<Item = Object<'a>>> {
        // SAFETY: it is an array, and asked only for what it has.
        unsafe {
            if !self.is(CFArrayGetTypeID()) {
                return None;
            }
            let many = CFArrayGetCount(self.as_ref());
            let one = move |i| self.part(CFArrayGetValueAtIndex(self.as_ref(), i));
            Some((0..many).filter_map(one))
        }
    }

    pub fn number(self) -> Option<u64> {
        const SIGNED_64: isize = 4;
        let mut value = 0i64;
        // SAFETY: it is a number, and `value` has the kind that is asked for.
        let fits = unsafe {
            self.is(CFNumberGetTypeID())
                && CFNumberGetValue(self.as_ref(), SIGNED_64, (&raw mut value).cast()) != 0
        };
        fits.then(|| u64::try_from(value).ok()).flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::*;

    unsafe extern "C" {
        fn CFRetain(object: CfRef) -> CfRef;
        fn CFGetRetainCount(object: CfRef) -> isize;
        fn CFNumberCreate(allocator: CfRef, kind: isize, value: *const c_void) -> CfRef;
        fn CFArrayCreate(
            allocator: CfRef,
            values: *const CfRef,
            count: isize,
            callbacks: *const c_void,
        ) -> CfRef;
        fn CFDictionaryCreate(
            allocator: CfRef,
            keys: *const CfRef,
            values: *const CfRef,
            count: isize,
            on_keys: *const c_void,
            on_values: *const c_void,
        ) -> CfRef;
        static kCFTypeArrayCallBacks: c_void;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
    }

    fn list(of: &[&Owned]) -> Owned {
        let of: Vec<_> = of.iter().map(|one| one.as_ref()).collect();
        // SAFETY: valid objects, which the list keeps for itself.
        unsafe {
            let callbacks = &raw const kCFTypeArrayCallBacks;
            let made = CFArrayCreate(ptr::null(), of.as_ptr(), of.len() as isize, callbacks);
            Owned::new(made).unwrap()
        }
    }

    fn dictionary(name: &Owned, value: &Owned) -> Owned {
        let (name, value) = (name.as_ref(), value.as_ref());
        // SAFETY: one valid key and one valid value, which it keeps for itself.
        unsafe {
            Owned::new(CFDictionaryCreate(
                ptr::null(),
                &raw const name,
                &raw const value,
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))
            .unwrap()
        }
    }

    fn number(value: i64) -> Owned {
        // SAFETY: 4 stands for a signed number of 64 bits.
        unsafe { Owned::new(CFNumberCreate(ptr::null(), 4, (&raw const value).cast())) }.unwrap()
    }

    fn fraction(value: f64) -> Owned {
        // SAFETY: 6 stands for a floating-point number of 64 bits.
        unsafe { Owned::new(CFNumberCreate(ptr::null(), 6, (&raw const value).cast())) }.unwrap()
    }

    /// macOS ends a process that gives nothing back.
    #[test]
    fn nothing_is_not_an_object() {
        // SAFETY: nothing needs to be released.
        assert!(unsafe { Owned::new(ptr::null()) }.is_none());
    }

    #[test]
    fn an_object_is_given_back_exactly_once() {
        let text = Owned::text(c"long enough to be a real object of its own").unwrap();
        let object = list(&[&text]);
        // SAFETY: a valid object.
        let holders = |object: &Owned| unsafe { CFGetRetainCount(object.as_ref()) };
        assert_eq!(holders(&object), 1);
        // SAFETY: a second right to the same object, which `second` gives back.
        let second = unsafe { Owned::new(CFRetain(object.as_ref())) }.unwrap();
        assert_eq!(holders(&object), 2);
        // Looking into it takes nothing and gives nothing.
        assert_eq!(second.borrow().all().unwrap().count(), 1);
        assert_eq!((holders(&object), holders(&text)), (2, 2));
        drop(second);
        assert_eq!((holders(&object), holders(&text)), (1, 2));
        drop(object);
        assert_eq!(holders(&text), 1);
    }

    #[test]
    fn what_is_of_another_kind_is_not_there() {
        let (name, other) = (Owned::text(c"a").unwrap(), Owned::text(c"b").unwrap());
        let seven = number(7);
        let (all, named) = (list(&[&seven, &name]), dictionary(&name, &seven));
        let found = named.borrow().get(&name).unwrap();
        assert_eq!(found.number(), Some(7));
        assert!(named.borrow().get(&other).is_none(), "it has only one");
        assert!(named.borrow().all().is_none() && seven.borrow().all().is_none());
        assert!(all.borrow().get(&name).is_none() && name.borrow().get(&name).is_none());
        let numbers: Vec<_> = all.borrow().all().unwrap().map(Object::number).collect();
        assert_eq!(numbers, [Some(7), None]);
        assert!(all.borrow().number().is_none());
        assert_eq!(list(&[]).borrow().all().unwrap().count(), 0);
        // What cannot be said as it is, is not said at all.
        assert_eq!(number(-1).borrow().number(), None);
        assert_eq!(number(i64::MAX).borrow().number(), Some(i64::MAX as u64));
        assert_eq!(fraction(0.5).borrow().number(), None);
    }
}
