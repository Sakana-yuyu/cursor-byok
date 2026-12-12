//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"errors"
	"image"
	"runtime"
	"strings"
	"syscall"
	"unsafe"

	ole "github.com/go-ole/go-ole"
	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

// 以下槽位对应 Windows SDK 的 UIAutomationClient.h。64 位 ABI 按指针传递 24 字节的 VARIANT。
const (
	uiaFromHandle        = 6
	uiaCreateCache       = 20
	uiaProperty          = 24
	uiaAnd               = 25
	uiaOr                = 28
	uiaOrArray           = 30
	cacheAdd             = 3
	elementFindAllCached = 8
	arrayLength          = 3
	arrayItem            = 4
	currentName          = 23
	cachedEnabled        = 60
	cachedID             = 61
	cachedClass          = 62
	cachedOffscreen      = 70
	cachedBox            = 75
	propertyBox          = 30001
	propertyType         = 30003
	propertyName         = 30005
	propertyEnabled      = 30010
	propertyID           = 30011
	propertyClass        = 30012
	propertyOffscreen    = 30022
	typeButton           = 50000
	matchSubstring       = 2
	treeDescendants      = 4
)

type uiaObject ole.IUnknown

func (p *uiaObject) release() {
	if p != nil {
		(*ole.IUnknown)(p).Release()
	}
}

//go:uintptrescapes
func (p *uiaObject) call(slot int, args ...uintptr) bool {
	if p == nil {
		return false
	}
	method := unsafe.Slice((*uintptr)(unsafe.Pointer(p.RawVTable)), slot+1)[slot]
	params := append([]uintptr{uintptr(unsafe.Pointer(p))}, args...)
	hr, _, _ := syscall.SyscallN(method, params...)
	runtime.KeepAlive(p)
	return int32(hr) >= 0
}

func (p *uiaObject) text(slot int) string {
	var value *int16
	if !p.call(slot, uintptr(unsafe.Pointer(&value))) || value == nil {
		return ""
	}
	defer ole.SysFreeString(value)
	if ole.SysStringLen(value) > 1024 {
		return ""
	}
	return ole.BstrToString((*uint16)(unsafe.Pointer(value)))
}

type automation struct {
	api, filter, cache *uiaObject
}

func newAutomation() (*automation, error) {
	if err := windows.CoInitializeEx(0, windows.COINIT_MULTITHREADED); err != nil && err != syscall.Errno(1) {
		return nil, err
	}
	api, err := ole.CreateInstance(ole.NewGUID("{ff48dba4-60ef-4201-aa87-54103eef594e}"), ole.NewGUID("{30cbe57d-d9d0-452a-ab13-7ac5ac4825ee}"))
	if err != nil {
		windows.CoUninitialize()
		return nil, err
	}
	a := &automation{api: (*uiaObject)(api)}
	if !a.prepare() {
		a.close()
		return nil, errors.New("无法初始化本地模型按钮定位")
	}
	return a, nil
}

func (a *automation) close() {
	a.cache.release()
	a.filter.release()
	a.api.release()
	windows.CoUninitialize()
}

func (a *automation) condition(property uintptr, text string, flags uintptr) *uiaObject {
	value := ole.NewVariant(ole.VT_I4, typeButton)
	if property != propertyType {
		str := ole.SysAllocStringLen(text)
		if str == nil {
			return nil
		}
		defer ole.SysFreeString(str)
		value = ole.NewVariant(ole.VT_BSTR, int64(uintptr(unsafe.Pointer(str))))
	}
	var out *uiaObject
	if !a.api.call(uiaProperty, property, uintptr(unsafe.Pointer(&value)), flags, uintptr(unsafe.Pointer(&out))) {
		return nil
	}
	return out
}

func (a *automation) prepare() bool {
	if !a.api.call(uiaCreateCache, uintptr(unsafe.Pointer(&a.cache))) {
		return false
	}
	for _, key := range []uintptr{propertyBox, propertyEnabled, propertyID, propertyClass, propertyOffscreen} {
		if !a.cache.call(cacheAdd, key) {
			return false
		}
	}
	var labels []*uiaObject
	defer func() {
		for _, c := range labels {
			c.release()
		}
	}()
	for _, name := range append(append([]string{}, fixedLabels...), localNames...) {
		cond := a.condition(propertyName, name, 0)
		if cond == nil {
			return false
		}
		labels = append(labels, cond)
	}
	locked := a.condition(propertyClass, lockedClass, matchSubstring)
	if locked == nil {
		return false
	}
	labels = append(labels, locked)
	var any, btn *uiaObject
	if !a.api.call(uiaOrArray, uintptr(unsafe.Pointer(&labels[0])), uintptr(len(labels)), uintptr(unsafe.Pointer(&any))) {
		return false
	}
	defer any.release()
	kind := a.condition(propertyType, "", 0)
	defer kind.release()
	if kind == nil || !a.api.call(uiaAnd, uintptr(unsafe.Pointer(kind)), uintptr(unsafe.Pointer(any)), uintptr(unsafe.Pointer(&btn))) {
		return false
	}
	defer btn.release()
	pane := a.condition(propertyID, "chat-title-", matchSubstring)
	defer pane.release()
	return pane != nil && a.api.call(uiaOr, uintptr(unsafe.Pointer(btn)), uintptr(unsafe.Pointer(pane)), uintptr(unsafe.Pointer(&a.filter)))
}

func (a *automation) controls(hwnd w32.HWND, scope uintptr) ([]control, bool) {
	var root, items *uiaObject
	if !a.api.call(uiaFromHandle, uintptr(hwnd), uintptr(unsafe.Pointer(&root))) {
		return nil, false
	}
	defer root.release()
	if !root.call(elementFindAllCached, scope, uintptr(unsafe.Pointer(a.filter)), uintptr(unsafe.Pointer(a.cache)), uintptr(unsafe.Pointer(&items))) {
		return nil, false
	}
	defer items.release()
	var n int32
	if !items.call(arrayLength, uintptr(unsafe.Pointer(&n))) || n < 0 || n > 32 {
		return nil, false
	}
	result := make([]control, 0, n)
	for i := int32(0); i < n; i++ {
		var obj *uiaObject
		if !items.call(arrayItem, uintptr(i), uintptr(unsafe.Pointer(&obj))) {
			return nil, false
		}
		item, ok := obj.control()
		obj.release()
		if !ok {
			return nil, false
		}
		result = append(result, item)
	}
	return result, true
}

func (p *uiaObject) control() (control, bool) {
	var offscreen, enabled int32
	var r w32.RECT
	if !p.call(cachedOffscreen, uintptr(unsafe.Pointer(&offscreen))) || !p.call(cachedEnabled, uintptr(unsafe.Pointer(&enabled))) || !p.call(cachedBox, uintptr(unsafe.Pointer(&r))) {
		return control{}, false
	}
	c := control{id: p.text(cachedID)}
	if !strings.Contains(c.id, "chat-title-") {
		c.class = p.text(cachedClass)
		c.name = p.text(currentName)
	}
	if offscreen == 0 && enabled != 0 {
		c.box = rectangle(&r)
	}
	return c, true
}

func rectangle(r *w32.RECT) image.Rectangle {
	return image.Rect(int(r.Left), int(r.Top), int(r.Right), int(r.Bottom))
}
