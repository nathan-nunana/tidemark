import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach, vi } from 'vitest';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

// The app keeps the screen in the address; each test starts without one.
afterEach(() => {
  window.history.replaceState(null, '', '/');
});
