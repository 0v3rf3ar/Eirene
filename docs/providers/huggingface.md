# Hugging Face

Run `/connect huggingface` and choose a model. Use a Hugging Face token with
permission to make calls to Inference Providers. Eirene also accepts
`HF_TOKEN` or the Eirene-specific `EIRENE_HUGGINGFACE_API_KEY` environment
variable. [Hugging Face token settings](https://huggingface.co/settings/tokens)

```sh
eirene --list-models huggingface
eirene --provider huggingface --model MODEL_ID -p "Summarize this project" --tools read --stream-json
```

Discovery lists chat models served by the Hugging Face router and gives priority
to models with routes that advertise tool support. Use a tool-capable model for
agent tasks. Append `:fastest`, `:cheapest`, or a specific provider suffix to a
model ID with `/model` or `--model` to choose a routing policy.
[Model catalog fields](https://huggingface.co/docs/inference-providers/hub-api) ·
[Routing policies](https://huggingface.co/docs/inference-providers/routing)

Hugging Face handles prompt caching automatically on routes that support it.
Eirene sends the conversation UUID to keep requests on the same route when
possible, including tool rounds and resumed sessions. Check `/usage` or
`sessions usage ID --json` for cached input tokens reported by the provider.
[Hugging Face prompt caching](https://huggingface.co/docs/inference-providers/prompt-caching)
