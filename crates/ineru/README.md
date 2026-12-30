<p align="center">
  <img src="https://raw.githubusercontent.com/ApiliumCode/aingle/main/assets/aingle.svg" alt="AIngle" width="112" height="112"/>
</p>

<p align="center">
  <strong>The Semantic Infrastructure for Intelligent Applications</strong>
</p>

<p align="center">
  <em>Enabling enterprises to build secure, scalable, and intelligent distributed systems</em>
</p>

<p align="center">
  <a href="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml"><img src="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml/badge.svg" alt="Build Status"></a>
  <a href="../LICENSE"><img src="https://img.shields.io/badge/License-Apache%202.0-blue.svg" alt="License"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.70%2B-orange.svg" alt="Rust"></a>
</p>

<p align="center">
  <a href="#enterprise-solutions">Solutions</a> •
  <a href="#key-capabilities">Capabilities</a> •
  <a href="#getting-started">Get Started</a> •
  <a href="https://apilium.com">Website</a>
</p>

---

# Ineru

This crate provides advanced memory management functionalities for the AIngle framework, focusing on optimizing data storage and retrieval for intelligent agents and semantic graphs.

## Local neural embeddings

Enable `neural-embeddings` to use `NeuralEmbedder` with multilingual-e5-small.
The model and tokenizer load entirely from disk. Set `ORT_DYLIB_PATH` to the
ONNX Runtime 1.24 shared library before starting the process. Restart after
correcting a failed runtime load. Pass a directory
containing `onnx/model.onnx`, `tokenizer.json`, `config.json`,
`tokenizer_config.json`, and `special_tokens_map.json` to
`NeuralEmbedder::from_path`.

Use `Embedder::embed_query` for searches and `Embedder::embed_passages` for
indexed text. Both methods add the E5 prefixes automatically. Ineru tokenizes
with Morpheme, runs batches of at most 32 passages, and returns normalized
384-dimensional vectors.

To run the model-backed tests, set `INERU_E5_MODEL_DIR` to the same directory
and run `cargo test -p ineru --features neural-embeddings`. Without that
variable, the tests look under `test-models/multilingual-e5-small` in this
crate. Without explicit paths, model-backed cases skip when the model or
runtime is unavailable.
