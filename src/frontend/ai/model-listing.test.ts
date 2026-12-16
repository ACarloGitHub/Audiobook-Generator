import { describe, expect, it } from "vitest";
import { parseModelList } from "./model-listing";

describe("model list reader", () => {
  it("reads the OpenAI-style shape and its context length", () => {
    const models = parseModelList({
      data: [{ id: "gpt-4o", context_length: 128000 }],
    });
    expect(models).toHaveLength(1);
    expect(models[0].id).toBe("gpt-4o");
    expect(models[0].contextLength).toBe(128000);
  });

  it("reads the Ollama shape, where the id is called name", () => {
    const models = parseModelList({ models: [{ name: "llama3" }] });
    expect(models.map((m) => m.id)).toEqual(["llama3"]);
  });

  it("reads llama.cpp's nested context size", () => {
    const models = parseModelList({
      data: [{ id: "local-model", meta: { n_ctx_train: 4096 } }],
    });
    expect(models[0].contextLength).toBe(4096);
  });

  it("accepts a bare array and drops duplicates", () => {
    const models = parseModelList([{ id: "a" }, { id: "a" }, { model: "b" }]);
    expect(models.map((m) => m.id)).toEqual(["a", "b"]);
  });

  it("returns an empty list for an unknown shape", () => {
    expect(parseModelList({ error: "nope" })).toEqual([]);
  });
});
