# Windows Cross Package Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** From Linux, cross-build and package `m3u8-player` as Win64 portable zip.

**Architecture:** mingw-w64 + rustc windows-gnu target + vendor win64 FFmpeg shared libs; shell script mirrors `package-windows.ps1` layout.

**Tech Stack:** bash, rustup, mingw-w64, BtbN FFmpeg win64 lgpl-shared, zip

## File map

- Create: `scripts/package-windows-cross.sh`
- Modify: `README.md`（交叉打包说明）
- Docs: specs/plans under `docs/superpowers/`

### Task 1: Cross package script + README

- [ ] Install deps / rust target / download FFmpeg if missing
- [x] Write `scripts/package-windows-cross.sh`
- [ ] Document in README
- [ ] Run script; produce zip under `dist/`
