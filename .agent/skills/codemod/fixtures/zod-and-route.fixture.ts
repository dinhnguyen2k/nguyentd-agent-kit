import { z } from 'zod';

export const formSchema = z.object({
  id: z.string().uuid('ID không hợp lệ').optional(),
  orgId: z.string().uuid(),
  // Không tự động đổi khi có string constraint hoặc receiver khác
  trimmed: z.string().trim().uuid(),
  external: otherLib.string().uuid(),
  displayName: z.string().catch(''),
});

export const routeSearchSchema = z.object({
  keyword: z.string().catch(''),
  withDefault: z.string().default('x').catch(''),
  page: z.number().optional().catch(undefined),
});
