import { DurableObject } from "cloudflare:workers";

const DAY_MS = 24 * 60 * 60 * 1000;
/**
 * How long after a live the link to its streamer is kept. With the daily sweep this stays
 * within the 32 days Cloudflare keeps TURN analytics.
 */
export const USAGE_RETENTION_MS = 31 * DAY_MS;

/** A live and the person who streamed it. Nothing about viewers. */
export interface LiveRecord {
  id: string;
  hostId: string;
  hostName: string;
  startedAt: number;
  endedAt: number | null;
}

const PREFIX = "live:";

/**
 * The only list that links a relay identifier to a streamer. One instance serves the
 * whole deployment.
 */
export class UsageDO extends DurableObject<Env> {
  /** Safe to repeat: a host that reconnects keeps the original start. */
  async started(live: { id: string; hostId: string; hostName: string }): Promise<void> {
    const saved = await this.ctx.storage.get<LiveRecord>(PREFIX + live.id);
    await this.ctx.storage.put<LiveRecord>(PREFIX + live.id, {
      ...live,
      startedAt: saved?.startedAt ?? Date.now(),
      endedAt: null
    });
    if ((await this.ctx.storage.getAlarm()) === null) await this.ctx.storage.setAlarm(Date.now() + DAY_MS);
  }

  async ended(id: string): Promise<void> {
    const saved = await this.ctx.storage.get<LiveRecord>(PREFIX + id);
    if (!saved || saved.endedAt !== null) return;
    await this.ctx.storage.put<LiveRecord>(PREFIX + id, { ...saved, endedAt: Date.now() });
  }

  /** Every record still within its retention. */
  async list(): Promise<LiveRecord[]> {
    const records = await this.ctx.storage.list<LiveRecord>({ prefix: PREFIX });
    return [...records.values()].filter((record) => !expired(record, Date.now()));
  }

  async alarm(): Promise<void> {
    const records = await this.ctx.storage.list<LiveRecord>({ prefix: PREFIX });
    let left = records.size;
    for (const [key, record] of records) {
      if (!expired(record, Date.now())) continue;
      await this.ctx.storage.delete(key);
      left -= 1;
    }
    if (left > 0) await this.ctx.storage.setAlarm(Date.now() + DAY_MS);
  }
}

/** A live whose end was never reported counts from its start. */
function expired(record: LiveRecord, now: number): boolean {
  return (record.endedAt ?? record.startedAt) + USAGE_RETENTION_MS <= now;
}
