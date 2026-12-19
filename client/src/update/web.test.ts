import { beforeEach, describe, expect, it, vi } from 'vitest';

import { latestPublished } from './web';

const mockFetch = vi.fn();

beforeEach(() => {
  vi.stubGlobal('fetch', mockFetch);
  mockFetch.mockReset();
});

describe('latestPublished', () => {
  it('reads the version the manifest beside the app names, from the root', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({ version: '1.0.117', platforms: {}, web: {} }),
    });

    await expect(latestPublished()).resolves.toBe('1.0.117');
    // Rooted, not relative: `./latest.json` from a session deep link would
    // resolve under the session's path, where the app's own fallback answers
    // 200 with the page - a silent null rather than an answer.
    const called: unknown = mockFetch.mock.calls[0]?.[0];
    const options = mockFetch.mock.calls[0]?.[1] as { signal?: unknown } | undefined;
    expect(called).toBe('/latest.json');
    expect(options?.signal, 'the fetch carries no abort signal').toBeInstanceOf(AbortSignal);
    expect(
      new URL(String(called), 'https://forge.example.com/session/Org/Project/orchestrator')
        .pathname,
    ).toBe('/latest.json');
  });

  it('answers null when nothing serves a manifest', async () => {
    mockFetch.mockResolvedValue({ ok: false, json: () => Promise.resolve({}) });

    await expect(latestPublished()).resolves.toBeNull();
  });

  it('answers null when the fetch itself fails', async () => {
    mockFetch.mockRejectedValue(new Error('offline'));

    await expect(latestPublished()).resolves.toBeNull();
  });

  it('answers null when the manifest carries no version', async () => {
    mockFetch.mockResolvedValue({ ok: true, json: () => Promise.resolve({ platforms: {} }) });

    await expect(latestPublished()).resolves.toBeNull();
  });

  it('answers null when the manifest fetch stalls past the bound', async () => {
    vi.useFakeTimers();
    try {
      let aborted = false;
      mockFetch.mockImplementation(
        (_url: string, options?: { signal?: AbortSignal }) =>
          new Promise((_, reject) => {
            options?.signal?.addEventListener('abort', () => {
              aborted = true;
              reject(new Error('aborted'));
            });
          }),
      );
      let outcome: string | null | undefined;
      const pending = latestPublished().then((version) => {
        outcome = version;
      });
      await vi.advanceTimersByTimeAsync(9_999);
      expect(outcome, 'under the bound').toBeUndefined();
      await vi.advanceTimersByTimeAsync(1);
      await pending;
      expect(aborted, 'the stalled fetch was not aborted at the deadline').toBe(true);
      expect(outcome, 'the stalled manifest answered a version').toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});
