/**
   @module live-reload

   A simple live-reload script. Types are currently manually synced with the back end.
  
   Since this emits ESM, there is no need to worry about the old IIFE-type dynamics:
   nothing here is global.
 */

declare global {
   interface JSON {
      parse(
         text: string,
         reviver?: (this: any, key: string, value: any) => unknown,
      ): unknown;
   }
}

const enum Level {
   Off = 0,
   Error = 1,
   Warn = 2,
   Info = 3,
   Debug = 4,
   Trace = 5,
}

const LEVEL_VALUES: Array<Level> = [
   Level.Off,
   Level.Error,
   Level.Warn,
   Level.Info,
   Level.Debug,
   Level.Trace,
];

const LS_KEY = 'lx:logLevel';

let events: EventSource | null = null;

connect();

function connect() {
   events = new EventSource('/live-reload');
   debug('created EventSource instance');

   events.addEventListener('open', (event) => {
      debug('EventSource connection opened');
      trace(event);
   });

   events.addEventListener('error', error);

   events.addEventListener('message', (message) => {
      debug('got message', message);
      // TODO:
      //
      // 1. Update the Serde config to send this as `type: 'Reload', values: ...`.
      // 2. Only reload if the path is relevant.
      let payload;
      try {
         payload = JSON.parse(message.data);
         debug('Parsed JSON payload of EventSource message', payload);
      } catch (e) {
         error('Deserializing EventSource message', e);
      }

      if (
         typeof payload === 'object' &&
         !!payload &&
         'Reload' in payload &&
         payload.Reload
      ) {
         debug('Specified reload paths were:', message.data.Reload);
         location.reload();
      } else if (
         typeof payload === 'object' &&
         !!payload &&
         'Failure' in payload &&
         typeof payload.Failure === 'object' &&
         !!payload.Failure &&
         'cause' in payload.Failure &&
         typeof payload.Failure.cause === 'string'
      ) {
         error('Site rebuild failed:\n', payload.Failure.cause);
      }
   });

   debug('added all EventSource listeners');
}

export function setLogLevel(value: Level) {
   globalThis.localStorage.setItem(LS_KEY, value.toString());
}

export function resetLogLevel() {
   globalThis.localStorage.removeItem(LS_KEY);
}

export function error(...messages: Array<unknown>) {
   if (logLevel() >= Level.Error) console.error('[error]', ...messages);
}

export function warn(...messages: Array<unknown>) {
   if (logLevel() >= Level.Warn) console.warn('[warning]', ...messages);
}

export function info(...messages: Array<unknown>) {
   if (logLevel() >= Level.Info) console.info('[info]', ...messages);
}

export function debug(...messages: Array<unknown>) {
   if (logLevel() >= Level.Debug) console.info('[debug]', ...messages);
}

export function trace(...messages: Array<unknown>) {
   if (logLevel() >= Level.Debug) console.info('[trace]', ...messages);
}

export function logLevel(): Level {
   const stored = globalThis.localStorage.getItem(LS_KEY);
   if (stored == null) {
      return Level.Info;
   }

   const parsed = Number(stored);
   if (!isLogLevel(parsed)) {
      error('Ignoring, and purging, invalid log level from storage', parsed);
      resetLogLevel();
      return Level.Info;
   }

   return parsed;
}

function isLogLevel(value: number): value is Level {
   return LEVEL_VALUES.includes(value);
}
