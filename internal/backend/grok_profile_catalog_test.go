package backend

import (
	"bytes"
	"net/http"
	"testing"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/internal/backend/server/config"
)

func TestGrokBuildProfileCatalog(t *testing.T) {
	client, mgr := grokProxyWithConfig(t, true, http.NotFoundHandler(), "first-model", func(c *config.Config) {
		c.Routing.GrokBuildProfile = "local"
		c.Routing.GrokBuildLocalModelID = "second"
		c.ModelAdapters[1].ID = "first"
		second := c.ModelAdapters[1]
		second.ID, second.ModelID, second.DisplayName = "second", "second-model", "本地所选"
		second.ReasoningEffort = "high"
		c.ModelAdapters = append(c.ModelAdapters, second)
	})
	rpc := connect.NewClient[ai.AvailableModelsRequest, ai.AvailableModelsResponse](client, grokTestAPI+"/aiserver.v1.AiService/AvailableModels")
	check := func(app, want string) {
		t.Helper()
		req := connect.NewRequest(&ai.AvailableModelsRequest{UseModelParameters: proto.Bool(true), UseReactModelPicker: proto.Bool(true)})
		req.Header().Set("X-Cursor-Client-App", app)
		resp, err := rpc.CallUnary(t.Context(), req)
		if err != nil {
			t.Fatal(err)
		}
		m := resp.Msg
		if len(m.Models) != 2 || m.Models[0].GetName() != want || m.GetComposerModelConfig().GetDefaultModel() != want {
			t.Fatalf("%s 的模型目录和默认值没有指向 %s", app, want)
		}
		if app == "glass" && (len(m.ModelNames) != 2 || m.ModelNames[0] != want) {
			t.Fatal("未同步原生模型名列表")
		}
		data, _ := proto.Marshal(m)
		if bytes.Contains(data, []byte("test-only-credential")) || bytes.Contains(data, []byte("127.0.0.1")) {
			t.Fatal("目录不能含供应商凭据或地址")
		}
		if want == "second" && (m.Models[0].GetClientDisplayName() != "本地所选" || !bytes.Contains(data, []byte("high"))) {
			t.Fatal("模型名称或推理档位缺失")
		}
	}
	check("glass", "second")
	check("ide", "first")
	c := mgr.Current()
	if c.ModelAdapters[1].ID != "first" {
		t.Fatal("排序污染了已保存的渠道")
	}
	c.Routing.GrokBuildProfile = "account"
	if _, err := mgr.Save(t.Context(), c); err != nil {
		t.Fatal(err)
	}
	check("glass", "first")
}
