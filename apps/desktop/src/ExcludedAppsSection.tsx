import { useEffect, useState } from "react";
import { api, type Settings, type SourceApp } from "./lib/api";
import { availablePicks, sameAppId } from "./lib/apps";
import { isMac } from "./lib/format";
import { CloseIcon } from "./icons";

interface Props {
  settings: Settings;
  save: (next: Settings) => Promise<void>;
}

/**
 * "Apps not to record": copies made in these apps are never read and leave a
 * hole. Apps are added from the ones seen copying since launch (kept in
 * memory only), or by typing the id.
 */
export function ExcludedAppsSection({ settings, save }: Props) {
  const [adding, setAdding] = useState(false);
  const [recent, setRecent] = useState<SourceApp[]>([]);
  const [manual, setManual] = useState("");
  const list = settings.excludedApps;

  // While the picker is open, follow new copies (the user may copy in another app).
  useEffect(() => {
    if (!adding) return;
    let alive = true;
    const refresh = () =>
      api
        .recentSourceApps()
        .then((r) => alive && setRecent(r))
        .catch(() => {});
    void refresh();
    const timer = setInterval(refresh, 2000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [adding]);

  const picks = availablePicks(recent, list, !isMac);
  const add = (app: SourceApp) => {
    if (list.some((a) => sameAppId(a.id, app.id, !isMac))) return;
    void save({ ...settings, excludedApps: [...list, app] });
  };
  const remove = (app: SourceApp) =>
    void save({ ...settings, excludedApps: list.filter((a) => a.id !== app.id) });
  const addManual = () => {
    const id = manual.trim();
    if (!id) return;
    add({ id, name: id });
    setManual("");
  };

  return (
    <section className="group-block" aria-labelledby="excluded-title">
      <h2 id="excluded-title" className="group-title">
        記録しないアプリ
      </h2>
      <div className="group">
        {list.map((app) => (
          <div className="field app-field" key={app.id}>
            <span className="app-label">
              <span className="app-name">{app.name || app.id}</span>
              <span className="app-id">{app.id}</span>
            </span>
            <button
              className="icon-button app-remove"
              aria-label={`${app.name || app.id} を外す`}
              title="外す"
              onClick={() => remove(app)}
            >
              <CloseIcon />
            </button>
          </div>
        ))}
        {list.length === 0 && !adding && (
          <div className="field">
            <span className="app-empty">まだありません</span>
          </div>
        )}
        {adding ? (
          <div className="field stack app-picker">
            <span className="app-picker-title">
              最近コピーしたアプリ
              <span className="field-hint">起動してからコピーのあったアプリ（保存はしません）</span>
            </span>
            {picks.length > 0 ? (
              <ul className="app-picks">
                {picks.map((app) => (
                  <li key={app.id}>
                    <button className="app-pick" onClick={() => add(app)}>
                      <span className="app-label">
                        <span className="app-name">{app.name || app.id}</span>
                        <span className="app-id">{app.id}</span>
                      </span>
                      <span className="app-pick-add">追加</span>
                    </button>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="app-picks-empty">
                {recent.length > 0 ? "最近のアプリはすべて追加済みです" : "除外したいアプリで何かコピーすると、ここに出ます"}
              </p>
            )}
            <span className="field-control wide">
              <input
                className="text-input mono grow"
                aria-label="アプリの ID"
                value={manual}
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => setManual(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") addManual();
                }}
                placeholder={isMac ? "com.example.app" : "Example.exe"}
              />
              <button className="button" disabled={!manual.trim()} onClick={addManual}>
                ID で追加
              </button>
              <button className="button" onClick={() => setAdding(false)}>
                完了
              </button>
            </span>
          </div>
        ) : (
          <div className="field">
            <button className="link-button" onClick={() => setAdding(true)}>
              ＋ 追加
            </button>
          </div>
        )}
      </div>
      <p className="group-note">ここにあるアプリでのコピーは中身を読まず、時刻だけを残します。</p>
    </section>
  );
}
