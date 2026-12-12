package main

import (
	"strings"
	"testing"
)

func TestGrokBuildRunReadyWireRule(t *testing.T) {
	const input = `syntax = "proto3";
package aiserver.v1;
message CursorRule {string name = 1;}
message OldRequest {
  repeated CursorRule non_file_rules = 6;
}
message RunInferenceRunReady {
  repeated CursorRule non_file_rules = 6;
}
`
	linked, err := linkGrokBuildRules(input)
	if err != nil || !strings.Contains(linked, `import "agent_v1.proto";`) || strings.Count(linked, "repeated .agent.v1.CursorRule non_file_rules = 6;") != 1 || strings.Count(linked, "repeated CursorRule non_file_rules = 6;") != 1 {
		t.Fatalf("同名规则类型未按消息区分 %v", err)
	}
	if second, err := linkGrokBuildRules(linked); err != nil || second != linked {
		t.Errorf("重复应用不幂等 %v", err)
	}
	if _, err := linkGrokBuildRules(strings.ReplaceAll(input, "= 6;", "= 7;")); err == nil {
		t.Error("字段编号发生变化应显式报错")
	}
	const rule = `
message CursorRule {
  string full_path = 1;
  string content = 2;
}
`
	agent, err := applyCompatibility(compatibilityAgentInput+rule, "agent_v1.proto")
	if err != nil || !strings.Contains(agent, "optional bool is_saved_user_rule = 18;") {
		t.Fatalf("缺少用户规则标记 %v", err)
	}
}
