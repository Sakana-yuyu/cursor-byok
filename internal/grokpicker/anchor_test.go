package grokpicker

import (
	"image"
	"testing"
)

const testChat = "5f39c00f-16c8-4a99-8adb-a659c91cd29a"

func composerFixture() []control {
	return []control{
		{id: "tabpanel-chat-title-pane-1-" + testChat, box: image.Rect(260, 35, 769, 798)},
		{id: "base-ui-_r_8v_", name: "Cursor Grok 4.6 Medium", box: image.Rect(497, 716, 680, 744)},
		{name: "这台电脑 环境", box: image.Rect(372, 760, 470, 788)},
	}
}

func TestGrokBuildComposerAnchor(t *testing.T) {
	for _, scale := range []int{1, 2} {
		for _, offset := range []image.Point{{}, {X: -2400, Y: -80}} {
			project := func(r image.Rectangle) image.Rectangle {
				return image.Rectangle{Min: r.Min.Mul(scale).Add(offset), Max: r.Max.Mul(scale).Add(offset)}
			}
			controls := composerFixture()
			for j := range controls {
				controls[j].box = project(controls[j].box)
			}
			result, ok := locate(project(image.Rect(0, 0, 1282, 801)), controls)
			if !ok || result.box != controls[1].box || result.chat != testChat {
				t.Fatalf("按钮偏离模型区域或选错对话 %+v", result)
			}
		}
	}
}

func TestGrokBuild336Draft(t *testing.T) {
	// 3.36.4 新建对话，150% 缩放。部分 WebView 不提供按钮的 CSS 类。
	win := image.Rect(482, 173, 2428, 1389)
	controls := []control{
		{name: "这台电脑，选择环境", box: image.Rect(1587, 590, 1742, 627)},
		{id: "base-ui-_r_7o_", name: "Grok 4.7", box: image.Rect(1861, 749, 1988, 786)},
	}
	for _, class := range []string{"", "ui-model-picker__trigger ui-model-picker__trigger--locked"} {
		controls[1].class = class
		got, ok := locate(win, controls)
		if !ok || got.box != controls[1].box || got.chat != "" {
			t.Fatalf("未识别 3.36 新建对话的模型入口 class=%q %+v", class, got)
		}
	}
	controls[1].class = "ui-model-picker__trigger"
	if _, ok := locate(win, controls); ok {
		t.Fatal("原生菜单可用时不应显示本地按钮")
	}
}

func TestGrokBuildRejectUnrelatedControl(t *testing.T) {
	win := image.Rect(0, 0, 1282, 801)
	for _, tc := range []struct {
		name string
		edit func([]control) []control
	}{
		{"原生菜单可用", func(v []control) []control { v[1].class = "ui-model-picker__trigger"; return v }},
		{"其他控件同名", func(v []control) []control { v[1].id = "chat-list"; return v }},
		{"云端环境", func(v []control) []control { v[2].name = "云端 环境"; return v }},
		{"选择语音", func(v []control) []control { v[1].name = "开始语音输入"; return v }},
		{"菜单脱离输入框", func(v []control) []control { v[1].box = v[1].box.Sub(image.Pt(0, 420)); return v }},
		{"屏外", func(v []control) []control { v[1].box = v[1].box.Sub(image.Pt(600, 0)); return v }},
		{"窗口内有两个候选", func(v []control) []control { return append(v, v[1]) }},
		{"会话不明确", func(v []control) []control { return append(v, v[0]) }},
		{"会话与标签不一致", func(v []control) []control {
			return append(v, control{id: tabPrefix + "pane-2-new-agent", box: image.Rect(227, 35, 433, 65)})
		}},
		{"未聚焦的子对话", func(v []control) []control {
			return append(v, control{id: tabPrefix + "pane-1-4c926ffc-c73d-4ac4-858e-2c2a2174a091", box: image.Rect(227, 35, 433, 65)})
		}},
		{"存在第二个对话栏", func(v []control) []control {
			return append(v, control{id: panePrefix + "pane-2-new-agent", box: image.Rect(775, 35, 1270, 690)})
		}},
		{"无效会话标识", func(v []control) []control { v[0].id = "tabpanel-chat-title-pane-1-not-a-uuid"; return v }},
		{"不可见", func(v []control) []control { v[1].box = image.Rectangle{}; return v }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if _, ok := locate(win, tc.edit(composerFixture())); ok {
				t.Error("错误显示本地按钮")
			}
		})
	}
}

func TestGrokBuildDraftAndLockedClass(t *testing.T) {
	v := composerFixture()[1:]
	v[0].class = "button ui-model-picker__trigger ui-model-picker__trigger--locked more"
	v[0].name = "Auto"
	v[0].box = image.Rect(540, 716, 680, 744)
	v[1].name = "This PC, select environment"
	anchor, ok := locate(image.Rect(0, 0, 1282, 801), v)
	if !ok || anchor.chat != "" {
		t.Fatal("新聊天必须单独标注默认值")
	}
}

func TestGrokBuildChatTitleAndDraft(t *testing.T) {
	window := image.Rect(0, 0, 1282, 801)
	full := append(composerFixture(), control{id: tabPrefix + "pane-1-" + testChat, box: image.Rect(270, 35, 441, 64)})
	if got, ok := locate(window, full); !ok || got.chat != testChat {
		t.Fatal("同一个聊天标签和面板不能误判成多栏")
	}
	for _, tc := range []struct{ prefix, suffix, want string }{
		{"tab-chat-title-pane-1-", testChat, testChat},
		{"tabpanel-chat-title-pane-1-", "new-agent", ""},
		{"tab-chat-title-pane-2-", "new-agent", ""},
	} {
		controls := composerFixture()
		controls[0].id = tc.prefix + tc.suffix
		controls[0].box = image.Rect(271, 35, 468, 68)
		got, ok := locate(window, controls)
		if !ok || got.chat != tc.want {
			t.Errorf("聊天面板与草稿识别错误 %s %+v", tc.prefix, got)
		}
	}
}

func TestGrokBuildWelcomeComposer(t *testing.T) {
	// 3.34.14 新建聊天页的环境选择在输入框上方，已有聊天的环境选择在下方。
	for _, factor := range []int{1, 2} {
		rect := func(x, y, right, bottom int) image.Rectangle {
			return image.Rect(x*factor, y*factor, right*factor, bottom*factor)
		}
		win := rect(0, 0, 1282, 801)
		button := control{id: "base-ui-_r_75_", name: "Cursor Grok 4.6 Medium", box: rect(852, 381, 1034, 409)}
		env := control{name: "这台电脑，选择环境", box: rect(714, 275, 811, 301)}
		tab := control{id: tabPrefix + "pane-1-new-agent", box: rect(271, 35, 468, 68)}
		for _, controls := range [][]control{{button, env}, {button, env, tab}} {
			got, ok := locate(win, controls)
			if !ok || got.chat != "" || got.box != button.box {
				t.Errorf("新聊天页未定位到模型入口，缩放 %d，控件数 %d", factor, len(controls))
			}
		}
		tab.id = tabPrefix + "pane-1-" + testChat
		unlocked := button
		unlocked.class = "ui-model-picker__trigger"
		remote := env
		remote.name = "云端，选择环境"
		detached := env
		detached.box = rect(714, 42, 811, 68)
		for _, wrong := range [][]control{{button, env, tab}, {unlocked, env}, {button, remote}, {button, detached}, {button, env, env}} {
			if _, ok := locate(win, wrong); ok {
				t.Error("不应覆盖已开放的菜单、云端环境或其他会话")
			}
		}
	}
}
