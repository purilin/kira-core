#!/bin/sh
# Test fixture for the ACP JSON-RPC handshake; exits on an unexpected frame.
set -eu
[ "$*" = 'acp --agent kira-chat --sandbox --disable-telemetry' ]
[ "$HOME" = "$PWD" ]
model=$(sed -n 's/^model: //p' .agents/agents/kira-chat.md)
case "$model" in flash|inherit) ;; *) exit 1 ;; esac
grep -q 'put the actual reply in a message_send call' .agents/agents/kira-chat.md
grep -q '^tools: \[\]$' .agents/agents/kira-chat.md
grep -q 'Kira test persona' .agents/agents/kira-chat.md

expect() {
    IFS= read -r line
    for token in "$@"; do
        case "$line" in
            *"$token"*) ;;
            *) exit 1 ;;
        esac
    done
}

expect '"id":1' '"method":"initialize"'
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"promptCapabilities":{"image":true}}}}'

expect '"id":2' '"method":"session/new"' '"mcpServers":[]'
if [ "$model" = inherit ]; then
    printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"test-session","configOptions":[{"id":"model","category":"model","type":"select","currentValue":"auto"}]}}'
    expect '"id":3' '"method":"session/set_config_option"' '"value":"gemini-fixture-low"'
    printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"configOptions":[{"id":"model","type":"select","currentValue":"gemini-fixture-low"},{"id":"thought_level","type":"select","currentValue":"low","options":[{"value":"low","name":"Low"}]}]}}'
    prompt_id=4
else
    printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"test-session"}}'
    prompt_id=3
fi

expect "\"id\":$prompt_id" '"method":"session/prompt"' 'available_kira_tools' 'AQID' 'image/webp' 'previous_kira_tool_result' 'succeeded'
printf '%s\n' '{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{"sessionId":"test-session"}}'
expect '"id":"permission"' '"outcome":"cancelled"'

printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ignore me"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test-session","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"ignore private reasoning"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test-session","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"{\"text\":\"\",\"calls\":[{\"name\":\"message_send\",\"arguments\":{\"text\":\"one\"}},"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test-session","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"{\"name\":\"message_send\",\"arguments\":{\"text\":\"two\"}}]}"}}}}'
printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn","usage":{"inputTokens":25,"outputTokens":9}}}\n' "$prompt_id"
