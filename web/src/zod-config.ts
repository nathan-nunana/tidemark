import { z } from 'zod';

// The server's Content-Security-Policy refuses eval, so zod would only log a
// refusal trying to compile its checks. Imported first, before any module
// builds a schema.
z.config({ jitless: true });
