// A step of an `action`.

/** A typed `yield`: `const saved = yield* call(api.save(draft))`. */
export function* call<T>(promise: Promise<T>): Generator<Promise<T>, T, unknown> {
  return (yield promise) as T;
}
