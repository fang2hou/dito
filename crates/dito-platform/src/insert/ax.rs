use std::ffi::c_void;

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};

type AXUIElementRef = *const c_void;

const AX_SUCCESS: i32 = 0;
/// `kAXValueTypeCFRange` from AXValue.h: the wrapper type of `AXSelectedTextRange` values.
const AX_VALUE_TYPE_CF_RANGE: u32 = 4;

#[repr(C)]
struct CFRange {
    location: isize,
    length: isize,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    safe fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    safe fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(element: AXUIElementRef, attribute: CFStringRef, value: *mut CFTypeRef) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
    fn AXUIElementCopyAttributeNames(element: AXUIElementRef, names: *mut CFArrayRef) -> i32;
    fn AXUIElementSetAttributeValue(element: AXUIElementRef, attribute: CFStringRef, value: CFTypeRef) -> i32;
    fn AXUIElementIsAttributeSettable(element: AXUIElementRef, attribute: CFStringRef, settable: *mut bool) -> i32;
    safe fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> i32;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> i32;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        parameter: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    safe fn AXValueGetTypeID() -> usize;
    fn AXValueCreate(value_type: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(value: CFTypeRef, the_type: u32, value: *mut c_void) -> bool;
}

/// Retained; released when dropped.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct AxElement(CFType);

// SAFETY: the wrapper owns one retain on an `AXUIElementRef`. Core Foundation documents retaining, releasing and
// querying an object nobody mutates as thread-safe (Threading Programming Guide, Thread Safety Summary), which covers
// `Clone`, `Drop` and `PartialEq` on any thread. The Accessibility client calls are not documented either way:
// AXUIElement.h names no thread for them, and this relies on each being a synchronous message to the target app that
// keeps no state tied to the calling thread. The one write to the handle itself, its messaging timeout, goes through
// `with_timeout`, which takes the element by value and must stay off an element another thread holds a clone of.
unsafe impl Send for AxElement {}
// SAFETY: as above. Clones share one element, so `Send` already lets two threads call into it at once, and `Sync`
// claims nothing more. A captured selection needs it to be held in an `Arc`.
unsafe impl Sync for AxElement {}

impl AxElement {
    pub(super) fn system_wide() -> Option<Self> {
        Self::adopt(AXUIElementCreateSystemWide()).map(Self::bounded)
    }

    pub(super) fn application(pid: i32) -> Option<Self> {
        Self::adopt(AXUIElementCreateApplication(pid)).map(Self::bounded)
    }

    fn adopt(created: AXUIElementRef) -> Option<Self> {
        // SAFETY: the Create functions return a +1 retained element or null; ownership passes to the wrapper.
        (!created.is_null()).then(|| Self(unsafe { CFType::wrap_under_create_rule(created) }))
    }

    fn bounded(self) -> Self {
        self.with_timeout(0.15)
    }

    /// Elements read from another element do not inherit its messaging timeout (the system default is seconds long).
    pub(super) fn with_timeout(self, seconds: f32) -> Self {
        // SAFETY: self owns a live AX element; the timeout is in seconds.
        unsafe { AXUIElementSetMessagingTimeout(self.raw(), seconds) };
        self
    }

    fn raw(&self) -> AXUIElementRef {
        self.0.as_CFTypeRef()
    }

    pub(super) fn attribute(&self, name: &str) -> Option<CFType> {
        let attribute = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: `self` holds a live element, `attribute` is a valid CFString and `value` a valid out-pointer.
        let status = unsafe { AXUIElementCopyAttributeValue(self.raw(), attribute.as_concrete_TypeRef(), &mut value) };
        // SAFETY: on success the call returns a +1 retained object, which `wrap_under_create_rule` adopts.
        (status == AX_SUCCESS && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
    }

    pub(super) fn string(&self, name: &str) -> Option<String> {
        self.attribute(name)?.downcast::<CFString>().map(|s| s.to_string())
    }

    /// The strings of an array attribute (`AXDOMClassList` on Chromium elements); empty when absent.
    pub(super) fn strings(&self, name: &str) -> Vec<String> {
        let Some(array) = self.attribute(name).and_then(|v| v.downcast::<CFArray>()) else {
            return Vec::new();
        };
        // SAFETY: the array's items are live CF objects; the get rule retains each one for the wrapper.
        array
            .iter()
            .filter_map(|item| unsafe { CFType::wrap_under_get_rule(*item) }.downcast::<CFString>())
            .map(|s| s.to_string())
            .collect()
    }

    pub(super) fn text_for_range(&self, start: usize, length: usize) -> Option<String> {
        let range = CFRange { location: start.try_into().ok()?, length: length.try_into().ok()? };
        let attribute = CFString::new("AXStringForRange");
        // SAFETY: AXValueCreate copies this CFRange into a retained AXValue.
        let value = unsafe { AXValueCreate(AX_VALUE_TYPE_CF_RANGE, (&raw const range).cast()) };
        if value.is_null() {
            return None;
        }
        // SAFETY: the non-null Create result is owned by this scope.
        let value = unsafe { CFType::wrap_under_create_rule(value) };
        let mut result = std::ptr::null();
        // SAFETY: the element, attribute, and range are live; result is a valid out-pointer.
        let status = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                self.raw(),
                attribute.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
                &mut result,
            )
        };
        if status != AX_SUCCESS || result.is_null() {
            return None;
        }
        // SAFETY: a successful Copy call returns an owned result.
        unsafe { CFType::wrap_under_create_rule(result) }.downcast::<CFString>().map(|text| text.to_string())
    }

    pub(super) fn count(&self, name: &str) -> Option<usize> {
        self.attribute(name)?.downcast::<CFNumber>()?.to_i64()?.try_into().ok()
    }

    /// `AXEnabled`, taken as true when the element does not say.
    pub(super) fn is_enabled(&self) -> bool {
        self.attribute("AXEnabled").is_none_or(|v| v.downcast::<CFBoolean>() == Some(CFBoolean::true_value()))
    }

    pub(super) fn integer(&self, name: &str) -> Option<i64> {
        self.attribute(name)?.downcast::<CFNumber>()?.to_i64()
    }

    /// Runs the element's `AXPress` action (a menu item's command). `true` when the app accepted it.
    pub(super) fn press(&self) -> bool {
        let action = CFString::new("AXPress");
        // SAFETY: `self` holds a live element and `action` is a valid CFString.
        unsafe { AXUIElementPerformAction(self.raw(), action.as_concrete_TypeRef()) == AX_SUCCESS }
    }

    /// Whether the attribute is the boolean true (`AXFocused` and friends come back as CFBoolean).
    pub(super) fn flag(&self, name: &str) -> bool {
        self.attribute(name).is_some_and(|v| v.downcast::<CFBoolean>() == Some(CFBoolean::true_value()))
    }

    pub(super) fn element(&self, name: &str) -> Option<Self> {
        self.attribute(name).filter(|value| value.type_of() == AXUIElementGetTypeID()).map(Self)
    }

    pub(super) fn children(&self) -> Vec<Self> {
        let Some(array) = self.attribute("AXChildren").and_then(|v| v.downcast::<CFArray>()) else {
            return Vec::new();
        };
        // SAFETY: the array's items are live CF objects; the get rule retains each one for the wrapper.
        array
            .iter()
            .map(|child| unsafe { CFType::wrap_under_get_rule(*child) })
            .filter(|child| child.type_of() == AXUIElementGetTypeID())
            .map(Self)
            .collect()
    }

    pub(super) fn selection(&self) -> Option<AxSelection> {
        self.attribute("AXSelectedTextRange").filter(|value| value.type_of() == AXValueGetTypeID()).map(AxSelection)
    }

    /// UTF-16 location and length of a range attribute.
    pub(super) fn range(&self, name: &str) -> Option<(usize, usize)> {
        self.attribute(name).filter(|value| value.type_of() == AXValueGetTypeID()).map(AxSelection)?.range()
    }

    pub(super) fn attribute_names(&self) -> Option<Vec<String>> {
        let mut names: CFArrayRef = std::ptr::null();
        // SAFETY: `self` holds a live element and `names` is a valid out-pointer.
        let status = unsafe { AXUIElementCopyAttributeNames(self.raw(), &mut names) };
        if status != AX_SUCCESS || names.is_null() {
            return None;
        }
        // SAFETY: on success the call returns a +1 retained CFArray of CFStrings, which is adopted here.
        let names = unsafe { CFArray::<CFString>::wrap_under_create_rule(names) };
        Some(names.iter().map(|name| name.to_string()).collect())
    }

    pub(super) fn set_true(&self, name: &str) -> bool {
        let attribute = CFString::new(name);
        // SAFETY: `self` holds a live element and both the attribute name and the CFBoolean value are valid.
        let status = unsafe {
            AXUIElementSetAttributeValue(
                self.raw(),
                attribute.as_concrete_TypeRef(),
                CFBoolean::true_value().as_CFTypeRef(),
            )
        };
        status == AX_SUCCESS
    }

    pub(super) fn is_settable(&self, name: &str) -> bool {
        let attribute = CFString::new(name);
        let mut settable = false;
        // SAFETY: `self` holds a live element, `attribute` is a valid CFString and `settable` a valid out-pointer.
        let status =
            unsafe { AXUIElementIsAttributeSettable(self.raw(), attribute.as_concrete_TypeRef(), &mut settable) };
        status == AX_SUCCESS && settable
    }

    pub(super) fn set_string(&self, name: &str, value: &str) -> bool {
        let attribute = CFString::new(name);
        let value = CFString::new(value);
        // SAFETY: `self` holds a live element and both the attribute name and the CFString value are valid.
        let status =
            unsafe { AXUIElementSetAttributeValue(self.raw(), attribute.as_concrete_TypeRef(), value.as_CFTypeRef()) };
        status == AX_SUCCESS
    }

    pub(super) fn pid(&self) -> i32 {
        let mut pid = 0;
        // SAFETY: `self` holds a live element and `pid` is a valid out-pointer.
        unsafe { AXUIElementGetPid(self.raw(), &mut pid) };
        pid
    }
}

pub(super) struct AxSelection(CFType);

impl AxSelection {
    /// UTF-16 offset where the selection starts, which is the caret when nothing is selected.
    pub(super) fn location(&self) -> Option<usize> {
        usize::try_from(self.read()?.location).ok()
    }

    /// UTF-16 location and length of the selection; the length is zero for a caret.
    pub(super) fn range(&self) -> Option<(usize, usize)> {
        let range = self.read()?;
        Some((usize::try_from(range.location).ok()?, usize::try_from(range.length).ok()?))
    }

    fn read(&self) -> Option<CFRange> {
        let mut range = CFRange { location: 0, length: 0 };
        // SAFETY: `AxElement::selection` builds this only from an AXValue, and `range` is a valid CFRange
        // out-buffer; the call writes through it only when the value holds a CFRange.
        let ok = unsafe { AXValueGetValue(self.0.as_CFTypeRef(), AX_VALUE_TYPE_CF_RANGE, (&raw mut range).cast()) };
        ok.then_some(range)
    }
}
