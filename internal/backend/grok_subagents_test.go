package backend

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	rpc "cursor/gen/aiserverv1/aiserverv1connect"
	"cursor/internal/backend/server/config"
)

func TestGrokBuildNativeSubagentPolicy(t *testing.T) {
	for _, pinned := range []bool{false, true} {
		wantName, policy, selection := "child-model", "none", "model"
		if pinned {
			wantName, policy, selection = "parent-model", "parent_pin", "inherit"
		}
		t.Run(policy, func(t *testing.T) {
			var calls atomic.Int32
			client := grokProxyWithModel(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				calls.Add(1)
				var request struct{ Model string }
				if json.NewDecoder(r.Body).Decode(&request) != nil || request.Model != wantName {
					t.Errorf("子代理渠道错误，得到 %s 预期 %s", request.Model, wantName)
				}
				nativeResponse(w)
			}), "parent-model", func(c *config.Config) {
				c.ModelAdapters[0].ID = "inactive"
				c.ModelAdapters[1].ID = "parent"
				other := c.ModelAdapters[1]
				other.ID, other.ModelID, other.DisplayName = "worker", "child-model", "子模型"
				c.ModelAdapters = append(c.ModelAdapters, other)
				if pinned {
					c.Routing.GrokBuildModelID = "parent"
				}
			})
			ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
			defer cancel()
			s := rpc.NewInferenceServiceClient(client, grokTestAPI).RunInference(ctx)
			defer s.CloseResponse()
			defer s.CloseRequest()
			first := nativeFirst("parent")
			child := &ai.InferenceRequestedModel{ModelId: "child-model"}
			disabled := &ai.InferenceRequestedModel{ModelId: "inactive"}
			first.GetRunRequest().SelectedSubagentModels = []*ai.InferenceRequestedModel{child, child, disabled}
			first.GetRunRequest().SubagentModelOverrides = []*ai.RunInferenceSubagentModelOverride{
				{SubagentType: "explore", Selection: &ai.RunInferenceSubagentModelOverride_Model{Model: child}},
				{SubagentType: "review", Selection: &ai.RunInferenceSubagentModelOverride_Disabled{Disabled: true}},
				{SubagentType: "tester", Selection: &ai.RunInferenceSubagentModelOverride_Inherit{Inherit: true}},
				{SubagentType: "missing", Selection: &ai.RunInferenceSubagentModelOverride_Model{Model: disabled}},
			}
			if err := s.Send(first); err != nil {
				t.Fatal(err)
			}
			m, err := s.Receive()
			if err != nil {
				t.Fatal(err)
			}
			cfg := m.GetRunReady().GetPromptModelMetadata().GetSubagentModelConfig()
			if cfg.GetForcePolicy() != policy || cfg.GetParentRequestedModelName() != "parent" || calls.Load() != 0 {
				t.Fatalf("子代理策略或预热调用有误 %v", cfg)
			}
			n := 2
			if pinned {
				n = 1
			}
			if len(cfg.Models) != n || cfg.Models[0].Slug != "parent" || (!pinned && cfg.Models[1].Slug != "worker") || pinned && cfg.GetForceModelId() != "parent" {
				t.Fatalf("子代理模型去重或禁用规则不符 %v", cfg)
			}
			choices := map[string]*ai.RunInferenceResolvedSubagentModelOverride{}
			for _, v := range cfg.Overrides {
				choices[v.SubagentType] = v
			}
			if choices["review"].GetKind() != "disabled" || choices["tester"].GetKind() != "inherit" || choices["explore"].GetKind() != selection || !pinned && (choices["missing"].GetKind() != "disabled" || choices["explore"].GetModelId() != "worker") {
				t.Fatalf("未遵守子代理单独设置 %v", cfg)
			}
			if err := s.Send(&ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_ResolveSubagentModels{ResolveSubagentModels: &ai.RunInferenceResolveSubagentModels{ResolutionId: "lookup", RequestedModels: []string{"child-model", "inactive", ""}}}}); err != nil {
				t.Fatal(err)
			}
			m, err = s.Receive()
			results := m.GetSubagentModelsResolved().GetModels()
			want := "worker"
			if pinned {
				want = "parent"
			}
			if err != nil || len(results) != 3 || results[0].GetResolvedSlug() != want || results[1].GetPolicy().GetValid() || results[2].GetPolicy().GetValid() {
				t.Fatalf("动态解析与运行策略不一致 %v %v", results, err)
			}
			req := nativeQuestion()
			req.RequestedModel = &ai.InferenceRequestedModel{ModelId: "parent"}
			req.SubagentType = proto.String("review")
			if err := s.Send(nativeInvoke("disabled", req)); err != nil {
				t.Fatal(err)
			}
			m, err = s.Receive()
			if err != nil || m.GetInvocationEnd().GetInvocationId() != "disabled" || m.GetInvocationEnd().GetError() == nil || calls.Load() != 0 {
				t.Fatalf("禁止的子代理不应调用模型 %v", err)
			}
			req.SubagentType = proto.String("explore")
			if err := s.Send(nativeInvoke("child", req)); err != nil {
				t.Fatal(err)
			}
			if err := s.Send(nativeFinish()); err != nil {
				t.Fatal(err)
			}
			for {
				m, err := s.Receive()
				if errors.Is(err, io.EOF) {
					break
				}
				if err != nil || m.GetInvocationEnd().GetError() != nil {
					t.Fatalf("子代理执行失败 %v", err)
				}
			}
			if calls.Load() != 1 {
				t.Fatalf("调用次数错误 %d", calls.Load())
			}
		})
	}
}
