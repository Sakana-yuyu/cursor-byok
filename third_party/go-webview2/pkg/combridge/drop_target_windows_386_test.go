//go:build windows && 386

package combridge

import (
	"runtime"
	"syscall"
	"testing"
	"unsafe"
)

type testDropTarget interface{ IUnknown }

// 从 Win32 调用端验证栈布局，避免仅测 Go 函数互调漏掉回调注册和栈宽错误。
func TestDropTargetCallbacks386(t *testing.T) {
	type point struct{ X, Y int32 }
	type dataObject struct{ marker uint32 }
	data := &dataObject{marker: 73}
	var effect uint32
	var calls []string
	check := func(method string, this uintptr, key uint32, p point, out *uint32) uintptr {
		if this != 0x1212 || key != 0x80000001 || p != (point{-1910, 967}) || out != &effect {
			t.Errorf("%s 参数错位 this=%#x key=%#x point=%+v effect=%p", method, this, key, p, out)
			return 0
		}
		calls = append(calls, method)
		*out = uint32(len(calls))
		return 0x80004005
	}
	withData := func(method string) func(uintptr, *dataObject, uint32, point, *uint32) uintptr {
		return func(this uintptr, d *dataObject, key uint32, p point, out *uint32) uintptr {
			if d != data {
				t.Errorf("%s 数据对象地址错位", method)
			}
			return check(method, this, key, p, out)
		}
	}
	RegisterVTable[IUnknown, testDropTarget]("{00000122-0000-0000-C000-000000000046}",
		withData("进入"),
		func(this uintptr, key uint32, p point, out *uint32) uintptr {
			return check("移动", this, key, p, out)
		},
		func(this uintptr) uintptr {
			calls = append(calls, "离开")
			return this
		},
		withData("放下"),
	)
	procs := vTableOf[testDropTarget]().ComProcs[3:]
	runtime.GC()
	x := int32(-1910)
	for i, name := range []string{"进入", "移动", "离开", "放下"} {
		var result uintptr
		switch i {
		case 2:
			result, _, _ = syscall.SyscallN(procs[i], 0x1212)
			if result != 0x1212 {
				t.Errorf("离开回调返回值错误 %#x", result)
			}
		case 1:
			result, _, _ = syscall.SyscallN(procs[i], 0x1212, 0x80000001, uintptr(x), 967, uintptr(unsafe.Pointer(&effect)))
		default:
			result, _, _ = syscall.SyscallN(procs[i], 0x1212, uintptr(unsafe.Pointer(data)), 0x80000001, uintptr(x), 967, uintptr(unsafe.Pointer(&effect)))
		}
		if len(calls) != i+1 || calls[i] != name {
			t.Fatalf("回调顺序错误 %v", calls)
		}
		if i != 2 && (result != 0x80004005 || effect != uint32(i+1)) {
			t.Fatalf("%s 返回值 %#x，输出参数 %d", name, result, effect)
		}
	}
}
