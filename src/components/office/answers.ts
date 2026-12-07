import type { OfficeSaveRequest } from "@/types/ipc";

/**
 * With the tracked-changes answer folded in: the refusal's answer repeats the clean-up, keeping the tracked
 * changes with "Author" as their author and without dates. Every preset that can be refused for them takes it.
 */
export function withAnswer(request: OfficeSaveRequest, anonymise: boolean): OfficeSaveRequest {
  if (!anonymise) return request;
  if (request.preset === "custom") return { ...request, edit: { ...request.edit, anonymiseTrackedChanges: true } };
  return { ...request, anonymiseTrackedChanges: true };
}
