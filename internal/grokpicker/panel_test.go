package grokpicker

import (
	"encoding/json"
	"image"
	"strings"
	"testing"

	local "cursor/internal/runtime"
)

func TestGrokBuildPanelGeometry(t *testing.T) {
	for _, tc := range []struct {
		work, trigger image.Rectangle
		dpi           int
		above, left   bool
	}{
		{image.Rect(0, 0, 1282, 801), image.Rect(497, 716, 680, 744), 96, true, false},
		{image.Rect(0, 0, 1282, 801), image.Rect(1032, 41, 1215, 69), 96, false, true},
		{image.Rect(-2400, -80, 0, 1500), image.Rect(-575, 1320, -210, 1376), 192, true, true},
		{image.Rect(0, 0, 352, 660), image.Rect(61, 400, 268, 428), 96, true, false},
	} {
		got, above, left := panelBounds(tc.work, tc.trigger, tc.dpi, 3)
		if got.Empty() || !got.In(tc.work) || above != tc.above || left != tc.left {
			t.Errorf("菜单方向或边界错误 %v / %v %v", got, above, left)
		}
	}
}

func TestGrokBuildPanelFitsFirstModels(t *testing.T) {
	for _, dpi := range []int{96, 120, 144, 192} {
		for _, width := range []int{340, 1280} {
			scale := func(n int) int { return (n*dpi + 48) / 96 }
			work := image.Rect(0, 0, scale(width), scale(960))
			trigger := image.Rect(scale(110), scale(60), scale(290), scale(88))
			for count := 1; count <= 7; count++ {
				box, _, _ := panelBounds(work, trigger, dpi, count)
				// 外边距、搜索框、Auto 和页脚共 187 像素，单列布局另需返回键。
				needed := 187 + count*32
				if width < 488 {
					needed += 17
				}
				if !box.In(work) || box.Dy() < scale(needed) {
					t.Errorf("第 %d 行被截断，窗口宽度 %d，DPI %d，实际高度 %d，至少需要 %d", count, width, dpi, box.Dy(), scale(needed))
				}
			}
		}
	}
}

func TestGrokBuildPanelChoice(t *testing.T) {
	m := menuFixture()
	m.Models[0].Effort = "medium"
	m.Models[0].Efforts = []string{"low", "medium", "high", "turbo"}
	m.Models[0].ID = "private-reference"
	m.DefaultID = ""
	data := panelSnapshot(m, false)
	raw, _ := json.Marshal(data)
	if strings.Contains(string(raw), "private-reference") || data.Current != -1 || buttonText(m, false) != "Auto" || data.Models[0].Effort != "Medium" || len(data.Models[0].Levels) != 4 {
		t.Fatal("默认值或菜单脱敏错误")
	}
	m.OverrideID = m.Models[0].ID
	m.OverrideEffort = "turbo"
	data = panelSnapshot(m, true)
	if data.Current != 0 || !data.Chat || data.Models[0].Effort != "turbo" {
		t.Fatal("未显示会话的实际档位")
	}
	for _, test := range []struct {
		a    panelAction
		want local.GrokBuildChoice
		ok   bool
	}{
		{panelAction{Kind: "model", Index: 0}, local.GrokBuildChoice{ID: "private-reference", Effort: "turbo"}, true},
		{panelAction{Kind: "model", Index: 1}, local.GrokBuildChoice{ID: "b"}, true},
		{panelAction{Kind: "level", Index: 0, Level: 2}, local.GrokBuildChoice{ID: "private-reference", Effort: "high"}, true},
		{panelAction{Kind: "level", Index: 0, Level: 9}, local.GrokBuildChoice{}, false},
		{panelAction{Kind: "model", Index: -1}, local.GrokBuildChoice{}, false},
		{panelAction{Kind: "model", Index: 3}, local.GrokBuildChoice{}, false},
		{panelAction{Kind: "auto"}, local.GrokBuildChoice{}, true},
		{panelAction{Kind: "more"}, local.GrokBuildChoice{}, false},
	} {
		if got, ok := test.a.selection(m); ok != test.ok || got != test.want {
			t.Errorf("选项 %v 得到 %v %t", test.a, got, ok)
		}
	}
}

func TestGrokBuildPanelRejectsStaleModel(t *testing.T) {
	before := menuFixture()
	before.Models[1].Efforts = []string{"medium", "high"}
	changed := menuFixture()
	changed.Models[1].Efforts = []string{"medium", "max"}
	chat := anchor{chat: testChat}
	if canChoose(chat, before, chat, changed, "b") {
		t.Fatal("旧菜单的档位编号不能映射到新配置")
	}
	if canChoose(chat, before, anchor{}, before, "b") {
		t.Fatal("会话切换到新聊天后不能修改默认模型")
	}
}

func TestGrokBuildPanelAutoFollowsDefault(t *testing.T) {
	m := menuFixture()
	panel := panelSnapshot(m, true)
	if panel.Current != -1 || panel.DefaultName != "GPT & 6.1" || buttonText(m, true) != "Auto" {
		t.Fatal("未单独选模的会话应勾选 Auto 并标明其实际模型")
	}
	if panelSnapshot(m, false).Current != 0 || buttonText(m, false) != "GPT & 6.1" {
		t.Fatal("未保留新对话的固定默认模型")
	}
	m.OverrideID = "a"
	if panelSnapshot(m, true).Current != 0 || buttonText(m, true) != "GPT & 6.1" {
		t.Fatal("明确选择同一模型后不应继续勾选 Auto")
	}
}
