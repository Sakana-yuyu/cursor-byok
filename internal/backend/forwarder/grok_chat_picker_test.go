package forwarder

import (
	"testing"

	modeladapter "cursor/internal/backend/agent/model"
)

func TestChatPickerCommandIsolation(t *testing.T) {
	for _, msg := range []modeladapter.Message{
		{Role: "assistant", Content: "选模型"},
		{Role: "tool", Content: "选模型 2"},
		{Role: "user", Content: "请解释以下内容\n<user_query>选模型</user_query>"},
		{Role: "user", Content: "选模型 2 之后会怎样？"},
		{Role: "user", ContentParts: []modeladapter.ContentPart{{Text: "引用"}, {Text: "选模型 2"}}},
		{Role: "user", ContentParts: []modeladapter.ContentPart{{Image: &modeladapter.ImageContent{}}, {Text: "<user_query>选模型</user_query>"}}},
	} {
		if parsePickerCommand(pickerUserText(msg)) != nil {
			t.Fatal("引用、附件、工具结果和普通消息不应触发选模")
		}
	}
	msgs := []modeladapter.Message{
		{Role: "user", Content: "说明这个功能"},
		{Role: "assistant", Content: pickerHeader + "  正常解答"},
		{Role: "user", Content: "<user_query>选模型</user_query>"},
		{Role: "assistant", Content: pickerHeader + "  ·  仅当前对话\n\n列表"},
		{Role: "user", Content: "选模型 1"},
		{Role: "assistant", Content: pickerHeader + "  当前对话从下一条消息起使用模型"},
		{Role: "user", Content: "继续"},
	}
	clean := withoutChatPickerHistory(msgs)
	if len(clean) != 3 || clean[1].Content != msgs[1].Content || clean[2].Content != "继续" {
		t.Fatal("未准确过滤本地菜单及对应指令")
	}
}
