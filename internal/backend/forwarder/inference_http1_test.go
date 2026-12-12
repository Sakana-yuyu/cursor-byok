package forwarder

import (
	"context"
	"testing"
	"time"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
)

func TestGrokBuildNativeSessionOrderAndShutdown(t *testing.T) {
	service := &Service{}
	s, err := service.inferenceSessions.get("stream", true)
	if err != nil {
		t.Fatal(err)
	}
	defer service.inferenceSessions.shutdown()
	for _, seq := range []int64{2, 0, 0, 1, 2} {
		msg := &inferenceInput{AppendSeq: uint64(seq + 1)}
		if err := s.append(t.Context(), seq, msg); err != nil {
			t.Fatal(err)
		}
	}
	for i := uint64(1); i <= 3; i++ {
		select {
		case m := <-s.input:
			if m.AppendSeq != i {
				t.Fatalf("消息顺序错误 %d", m.AppendSeq)
			}
		default:
			t.Fatal("缺少上传消息")
		}
	}
	if len(s.input) > 0 || len(s.pending) > 0 {
		t.Fatal("有重复的待执行消息")
	}
	if err := s.append(t.Context(), 70, &inferenceInput{}); connect.CodeOf(err) != connect.CodeOutOfRange {
		t.Fatal("乱序消息没有边界")
	}
	sub, err := service.subscribeInference("other")
	if err != nil {
		t.Fatal(err)
	}
	defer sub.read.Unlock()
	if _, err := service.subscribeInference("other"); connect.CodeOf(err) != connect.CodeAlreadyExists {
		t.Fatal("同一个运行有两个下行消费者")
	}
	service.inferenceSessions.shutdown()
	select {
	case _, ok := <-sub.output:
		if ok {
			t.Fatal("关闭后仍然写出")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("未握手的会话没有退出")
	}
	if _, err := service.inferenceSessions.get("late", true); connect.CodeOf(err) != connect.CodeUnavailable {
		t.Fatal("停机后仍能创建会话")
	}
}

func TestGrokBuildNativeFirstAppend(t *testing.T) {
	service := &Service{}
	defer service.inferenceSessions.shutdown()
	mk := func(id string) *ai.BidiAppendRequest {
		wire, _ := proto.Marshal(&inferenceInput{Message: &ai.RunInferenceClientMessage_RunRequest{RunRequest: &ai.RunInferenceRunRequest{ConversationId: id, RequestedModel: &ai.InferenceRequestedModel{ModelId: "local"}}}})
		return &ai.BidiAppendRequest{DataBinary: wire}
	}
	if ok, _ := service.appendInference(t.Context(), "legacy", mk("\x12\x03abc")); ok {
		t.Fatal("嵌套的 Agent 会话状态被识别为推理协议")
	}
	first := mk("conversation")
	if ok, err := service.appendInference(t.Context(), "native", first); !ok || err != nil {
		t.Fatalf("推理握手未被识别 %v", err)
	}
	first.Data = "ab"
	if ok, err := service.appendInference(t.Context(), "native", first); !ok || connect.CodeOf(err) != connect.CodeInvalidArgument {
		t.Fatal("冲突的双编码未拒绝")
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := service.serveInference(ctx, "not-started", make(chan *inferenceInput), nil); err != context.Canceled {
		t.Fatal("连接已取消仍等待握手")
	}
}
