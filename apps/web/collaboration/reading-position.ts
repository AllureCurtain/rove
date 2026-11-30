export interface ReadingPosition {
  scrollTop: number;
  follow: boolean;
}

export const BOTTOM_TOLERANCE_PX = 32;
export const UPWARD_RELEASE_PX = 4;

export function readingPositionKey(
  sessionId: string,
  taskId: string,
  attemptNo: number,
): string {
  return JSON.stringify([sessionId, taskId, attemptNo]);
}

/** Module-level so closing a tab or collapsing the inspector can restore the
 * exact reading position even though the pane subtree unmounts. */
export class ReadingPositionRegistry {
  private positions = new Map<string, ReadingPosition>();

  save(key: string, position: ReadingPosition): void {
    this.positions.set(key, {
      scrollTop: Math.max(0, position.scrollTop),
      follow: position.follow,
    });
    if (this.positions.size > 200) {
      const oldest = this.positions.keys().next().value;
      if (oldest) this.positions.delete(oldest);
    }
  }

  load(key: string): ReadingPosition | null {
    return this.positions.get(key) ?? null;
  }

  delete(key: string): void {
    this.positions.delete(key);
  }

  clear(): void {
    this.positions.clear();
  }
}

export const subtaskReadingPositions = new ReadingPositionRegistry();

export function distanceFromBottom(
  scrollHeight: number,
  clientHeight: number,
  scrollTop: number,
): number {
  return Math.max(0, scrollHeight - clientHeight - scrollTop);
}

export function isAtBottom(
  scrollHeight: number,
  clientHeight: number,
  scrollTop: number,
  tolerance = BOTTOM_TOLERANCE_PX,
): boolean {
  return (
    distanceFromBottom(scrollHeight, clientHeight, scrollTop) <= tolerance
  );
}

/** A real upward movement releases follow; content growth while the reader is
 * stationary must not be mistaken for an upward scroll. Returning to the
 * bottom re-pins automatically. */
export function nextFollowState(input: {
  previousTop: number;
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
  follow: boolean;
}): boolean {
  if (
    isAtBottom(input.scrollHeight, input.clientHeight, input.scrollTop)
  ) {
    return true;
  }
  if (
    input.follow &&
    input.scrollTop + UPWARD_RELEASE_PX < input.previousTop
  ) {
    return false;
  }
  return input.follow;
}
