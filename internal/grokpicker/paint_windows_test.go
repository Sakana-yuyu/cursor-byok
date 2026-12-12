//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"image"
	"image/color"
	"image/png"
	"os"
	"testing"
	"unsafe"

	"github.com/wailsapp/wails/v3/pkg/w32"
)

// 在内存位图上检查实际 GDI 绘制，不抓取屏幕或其他窗口。
func TestGrokBuildDrawButton(t *testing.T) {
	const width = 184
	const height = 24
	dc := w32.CreateCompatibleDC(0)
	if dc == 0 {
		t.Fatal("内存绘图失败")
	}
	defer w32.DeleteDC(dc)
	desc := w32.BITMAPINFO{}
	desc.BmiHeader = w32.BITMAPINFOHEADER{BiSize: uint32(unsafe.Sizeof(desc.BmiHeader)), BiWidth: width, BiHeight: -height, BiPlanes: 1, BiBitCount: 32}
	var pixels unsafe.Pointer
	bitmap := w32.CreateDIBSection(dc, &desc, 0, &pixels, 0, 0)
	if bitmap == 0 || pixels == nil {
		t.Fatal("位图创建失败")
	}
	defer w32.DeleteObject(bitmap)
	old := w32.SelectObject(dc, bitmap)
	defer w32.SelectObject(dc, old)
	preview := image.NewRGBA(image.Rect(0, 0, width, height*6))
	for i, label := range []string{"Auto", "Auto", "deepseek-v4.1-flash-1017", "gpt-6.2-sol", "deepseek-v4.1-flash-1017", "自定义模型 · 长名称会自动省略"} {
		drawButton(dc, w32.RECT{Right: width, Bottom: height}, label, i >= 4, i%2 == 1)
		gdi32.NewProc("GdiFlush").Call()
		raw := unsafe.Slice((*byte)(pixels), width*height*6)
		var ink [3]int
		for y := 0; y < height; y++ {
			for x := 0; x < width; x++ {
				p := 4 * (y*width + x)
				preview.Set(x, i*height+y, color.RGBA{raw[p+2], raw[p+1], raw[p], 255})
				if raw[p] != raw[0] || raw[p+1] != raw[1] || raw[p+2] != raw[2] {
					switch {
					case x < 32:
						ink[0]++
					case x >= width-18:
						ink[2]++
					default:
						ink[1]++
					}
				}
			}
		}
		if ink[1] < 16 || ink[2] < 2 || (i < 2 && ink[0] != 0) {
			t.Fatalf("按钮留白、模型名或下拉箭头异常 %v", ink)
		}
	}
	if path := os.Getenv("GROK_PICKER_TEST_PREVIEW"); path != "" {
		file, err := os.Create(path)
		if err != nil {
			t.Fatal(err)
		}
		defer file.Close()
		if err := png.Encode(file, preview); err != nil {
			t.Fatal(err)
		}
	}
}
