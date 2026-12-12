package backend

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/internal/appdata"
	"cursor/internal/historymetrics"
)

func TestGrokBuildNativeTurnMetrics(t *testing.T) {
	var fail atomic.Bool
	client, model := nativeModelClient(t, http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		if fail.Load() {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		nativeResponse(w)
	}))
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	defer cancel()
	run := func(id string, calls int, first, last *ai.RunInferenceClientMessage) {
		t.Helper()
		stream := client.RunInference(ctx)
		defer stream.CloseResponse()
		stream.RequestHeader().Set("X-Request-Id", id)
		if err := stream.Send(first); err != nil {
			t.Fatal(err)
		}
		if ready, err := stream.Receive(); err != nil || ready.GetRunReady() == nil {
			t.Fatalf("握手失败 %v", err)
		}
		for i := range calls {
			if err := stream.Send(nativeInvoke(fmt.Sprint(i), nativeQuestion())); err != nil {
				t.Fatal(err)
			}
			for {
				msg, err := stream.Receive()
				if err != nil {
					t.Fatal(err)
				}
				if msg.GetInvocationEnd() != nil {
					break
				}
			}
		}
		if err := stream.Send(last); err != nil {
			t.Fatal(err)
		}
		stream.CloseRequest()
		if _, err := stream.Receive(); !errors.Is(err, io.EOF) {
			t.Fatalf("结束推理失败 %v", err)
		}
	}

	warm := nativeFirst(model)
	warm.GetRunRequest().Prewarm = true
	run("empty", 0, warm, nativeFinish())
	run("tools", 2, warm, nativeFinish())
	run("tools", 2, warm, nativeFinish())
	child := nativeFirst(model)
	child.GetRunRequest().SubagentTypeName = proto.String("explore")
	run("child", 1, child, nativeFinish())
	summary := nativeFirst(model)
	summary.GetRunRequest().IsSummarizeAction = proto.Bool(true)
	run("summary", 1, summary, nativeFinish())
	abort := nativeFinish()
	abort.GetFinishRun().Aborted = true
	run("abort", 1, nativeFirst(model), abort)
	incomplete := nativeFinish()
	incomplete.GetFinishRun().TurnCompleted = proto.Bool(false)
	run("incomplete", 1, nativeFirst(model), incomplete)
	fail.Store(true)
	run("failure", 1, nativeFirst(model), nativeFinish())

	// 等待用量存储合并写入，检查客户端实际读取的文件。
	for deadline := time.Now().Add(5 * time.Second); ; {
		got, err := historymetrics.LoadUsageSummary(appdata.UsageFilePath(), false, nil)
		if err != nil {
			t.Fatal(err)
		}
		if got.ProviderCallsTotal == 7 || time.Now().After(deadline) {
			if got.ProviderCallsTotal != 7 || got.TurnsTotal != 4 || got.ValidTurnsTotal != 1 || got.InvalidTurnsTotal != 3 {
				t.Fatalf("调用/轮次/有效/异常 = %d/%d/%d/%d，期望 7/4/1/3", got.ProviderCallsTotal, got.TurnsTotal, got.ValidTurnsTotal, got.InvalidTurnsTotal)
			}
			return
		}
		time.Sleep(50 * time.Millisecond)
	}
}
