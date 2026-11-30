import { useCallback, useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { MAX_VOLUME, getName, getRememberedViewer, rememberViewer, tokenFor, type StreamSettings } from "./identity";
import type { Route } from "./route";
import { getDisplayMediaSupported, listAudioInputs, requestAudioAccess, type AudioInput } from "./rtc";
import { useHost, type Viewer } from "./useHost";
import { useViewer } from "./useViewer";
import { useTurn } from "./turn";
import { useZoom, zoomLabel, zoomPhase, zoomTransform } from "./zoom";

type Role = { kind: "loading" } | { kind: "host"; token: string } | { kind: "viewer" };

export function Stage({ roomId }: { roomId: string }) {
  const [role, setRole] = useState<Role>({ kind: "loading" });

  useEffect(() => {
    const token = tokenFor(roomId);
    setRole(token ? { kind: "host", token } : { kind: "viewer" });
  }, [roomId]);

  if (role.kind === "loading") return <main className="stage" data-state="loading" />;
  if (role.kind === "host") return <HostStage roomId={roomId} token={role.token} />;
  return <ViewerStage key={roomId} roomId={roomId} />;
}

// ---------------------------------------------------------------------------
// Host

function HostStage({ roomId, token }: { roomId: string; token: string }) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const host = useHost(roomId, token, videoRef);
  const [toast, showToast] = useToast();
  const [supported, setSupported] = useState(true);
  const stageRef = useRef<HTMLElement | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [watchersOpen, setWatchersOpen] = useState(false);
  const hudHidden = useAutoHideHud(stageRef, host.status === "live", settingsOpen || watchersOpen);

  useEffect(() => {
    setSupported(getDisplayMediaSupported());
  }, []);

  const changeSource = async () => {
    setSettingsOpen(false);
    const switched = await host.switchSource();
    if (switched) showToast("Transmitindo a nova fonte.");
  };

  const onShare = async () => {
    const result = await host.start();
    if (!result.started) return;
    if (result.copied) showToast("Link copiado. Cole no Discord.");
    else showToast("Transmitindo. Use Copiar link para pegar o seu.");
  };

  const copy = async () => {
    const ok = await copyText(host.link);
    showToast(ok ? "Link copiado." : "Não foi possível copiar. Selecione o endereço na barra.");
  };

  const state = host.status === "live" ? "live" : host.status === "starting" ? "connecting" : "host-idle";

  return (
    <>
      <main ref={stageRef} className={`stage${hudHidden ? " hud-hidden" : ""}`} data-state={state}>
        <video ref={videoRef} id="video" autoPlay playsInline muted />

        {host.status === "idle" && (
          <section className="panel">
            <div className="panel-icon">
              <ScreenIcon />
            </div>
            <h1>Compartilhe a sua tela</h1>
            <p className="lead">Escolha uma janela e o link é copiado. Cole no Discord.</p>
            <button className="btn btn-primary btn-big" type="button" onClick={onShare} disabled={!supported}>
              Compartilhar a tela
            </button>
            {host.error && <p className="hint hint-error">{host.error}</p>}
            {supported && <AudioSourcePicker settings={host.settings} onChange={host.updateSettings} />}
            {!supported && (
              <p className="hint">
                Este navegador não compartilha a tela. Abra a página no Chrome, Edge, Firefox ou Safari em um
                computador.
              </p>
            )}
            <p className="hint">
              O consumo de retransmissão da live fica ligado à sua conta por até 32 dias.{" "}
              <a className="link-btn" href="/privacidade" target="_blank" rel="noreferrer">
                Privacidade
              </a>
            </p>
          </section>
        )}

        {host.status === "starting" && (
          <div className="connecting">
            <span className="spinner" aria-hidden="true" />
            <span>Escolha o que compartilhar</span>
          </div>
        )}

        {host.status === "live" && host.audioNotice && (
          <p className="audio-alert" role="alert">
            {host.audioNotice}
          </p>
        )}

        {host.status === "live" && (
          <div className="hud">
            <div className="hud-left">
              <span className="live-badge">Ao vivo</span>
              <span className="hud-name">Sua tela</span>
              <Watchers
                viewers={host.viewers}
                you={null}
                name={host.name}
                onName={host.setName}
                open={watchersOpen}
                onToggle={() => setWatchersOpen((o) => !o)}
                onClose={() => setWatchersOpen(false)}
              />
            </div>
            <div className="hud-right">
              <button className="btn btn-ghost" type="button" onClick={changeSource}>
                <SwitchIcon />
                Trocar fonte
              </button>
              <button
                className={`btn btn-ghost${settingsOpen ? " is-on" : ""}`}
                type="button"
                aria-haspopup="true"
                aria-expanded={settingsOpen}
                onPointerDown={(e) => e.stopPropagation()}
                onClick={() => setSettingsOpen((o) => !o)}
              >
                <GearIcon />
                Configurações
              </button>
              <button className="btn btn-ghost" type="button" onClick={copy}>
                Copiar link
              </button>
              <button className="btn btn-danger" type="button" onClick={() => host.stop()}>
                Parar de transmitir
              </button>
            </div>
            {settingsOpen && (
              <StreamSettingsPopover
                settings={host.settings}
                hasAudioTrack={host.hasAudioTrack}
                onChange={host.updateSettings}
                onChangeSource={changeSource}
                onClose={() => setSettingsOpen(false)}
              />
            )}
          </div>
        )}
      </main>
      <Toast message={toast} />
    </>
  );
}

// ---------------------------------------------------------------------------
// Stream settings (host only)

interface StreamSettingsPopoverProps {
  settings: StreamSettings;
  hasAudioTrack: boolean;
  onChange: (patch: Partial<StreamSettings>) => void;
  onChangeSource: () => void;
  onClose: () => void;
}

function StreamSettingsPopover({ settings, hasAudioTrack, onChange, onChangeSource, onClose }: StreamSettingsPopoverProps) {
  const ref = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const onDown = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [onClose]);

  return (
    <div className="popover popover-hud" ref={ref} role="dialog" aria-label="Configurações da transmissão">
      <Segmented
        label="Resolução"
        value={settings.resolution}
        options={[
          { value: "720", label: "720p" },
          { value: "1080", label: "1080p" },
          { value: "source", label: "Original" }
        ]}
        onChange={(resolution) => onChange({ resolution })}
      />
      <Segmented
        label="Fluidez"
        value={settings.fps}
        options={[
          { value: 30, label: "30 fps" },
          { value: 60, label: "60 fps" }
        ]}
        onChange={(fps) => onChange({ fps })}
      />
      <Segmented
        label="Priorizar"
        value={settings.optimize}
        options={[
          { value: "auto", label: "Automático" },
          { value: "motion", label: "Movimento" },
          { value: "detail", label: "Texto" }
        ]}
        onChange={(optimize) => onChange({ optimize })}
      />
      <div className="setting">
        <div className="setting-label">Áudio</div>
        {hasAudioTrack ? (
          <Segmented
            value={settings.audio}
            options={[
              { value: true, label: "Ligado" },
              { value: false, label: "Desligado" }
            ]}
            onChange={(audio) => onChange({ audio })}
          />
        ) : settings.audioDevice ? (
          <p className="setting-note">
            O dispositivo escolhido não está enviando áudio.{" "}
            <button className="link-btn" type="button" onClick={() => onChange({ audioDevice: settings.audioDevice })}>
              Tentar de novo
            </button>
          </p>
        ) : (
          <p className="setting-note">
            Esta captura não tem som. Use{" "}
            <button className="link-btn" type="button" onClick={onChangeSource}>
              Trocar fonte
            </button>{" "}
            e marque a opção de compartilhar o áudio na janela do navegador.
          </p>
        )}
      </div>
      <AudioSourcePicker settings={settings} onChange={onChange} />
      <p className="setting-note">
        As mudanças valem na hora. Resolução e fluidez são limites; o navegador usa o que a fonte permite.
      </p>
    </div>
  );
}

interface AudioSourcePickerProps {
  settings: StreamSettings;
  onChange: (patch: Partial<StreamSettings>) => void;
}

/** Lets the host send a virtual audio cable instead of the capture's own sound (the only option in Firefox). */
function AudioSourcePicker({ settings, onChange }: AudioSourcePickerProps) {
  const [devices, setDevices] = useState<AudioInput[]>([]);
  const [denied, setDenied] = useState(false);

  useEffect(() => {
    const refresh = () => void listAudioInputs().then(setDevices);
    refresh();
    navigator.mediaDevices?.addEventListener?.("devicechange", refresh);
    return () => navigator.mediaDevices?.removeEventListener?.("devicechange", refresh);
  }, []);

  const showDevices = async () => {
    const granted = await requestAudioAccess();
    setDenied(!granted);
    setDevices(await listAudioInputs());
  };

  const selected = settings.audioDevice;
  const missing = selected !== "" && !devices.some((d) => d.id === selected);

  return (
    <div className="setting">
      <label className="setting-label" htmlFor="audio-source">
        Fonte de áudio
      </label>
      <select
        id="audio-source"
        className="select"
        value={selected}
        onChange={(e) => {
          const id = e.currentTarget.value;
          onChange({ audioDevice: id, audioDeviceLabel: devices.find((d) => d.id === id)?.label ?? "" });
        }}
      >
        <option value="">Captura da tela</option>
        {missing && <option value={selected}>{settings.audioDeviceLabel || "Dispositivo salvo"}</option>}
        {devices.map((d) => (
          <option key={d.id} value={d.id}>
            {d.label}
          </option>
        ))}
      </select>
      {devices.length === 0 && (
        <button className="link-btn" type="button" onClick={showDevices}>
          Mostrar dispositivos de áudio
        </button>
      )}
      {denied && <p className="setting-note">O acesso ao áudio foi bloqueado. Permita o microfone para este site.</p>}
      {selected !== "" && (
        <p className="setting-note">
          Quem assiste ouve só este dispositivo. Escolha um cabo virtual, como "CABLE Output", e não o microfone.
        </p>
      )}
    </div>
  );
}

interface SegmentedProps<T> {
  label?: string;
  value: T;
  options: Array<{ value: T; label: string }>;
  onChange: (value: T) => void;
}

function Segmented<T extends string | number | boolean>({ label, value, options, onChange }: SegmentedProps<T>) {
  const control = (
    <div className="seg" role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <button
          key={String(option.value)}
          type="button"
          role="radio"
          aria-checked={option.value === value}
          className={option.value === value ? "is-on" : ""}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
  if (!label) return control;
  return (
    <div className="setting">
      <div className="setting-label">{label}</div>
      {control}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Viewer

/** Nobody connects to the room before saying how they want to appear, unless this browser remembers. */
function ViewerStage({ roomId }: { roomId: string }) {
  // Only rendered in the browser, after the role is known.
  const [nickname, setNickname] = useState<string | null>(getRememberedViewer);

  if (nickname === null) {
    return (
      <JoinGate
        onJoin={(chosen, remember) => {
          rememberViewer(remember ? chosen : null);
          setNickname(chosen);
        }}
      />
    );
  }
  return <ViewerRoom roomId={roomId} initialName={nickname} />;
}

function JoinGate({ onJoin }: { onJoin: (nickname: string, remember: boolean) => void }) {
  // A name typed here before this screen existed is offered again.
  const [nickname, setNickname] = useState(getName);
  const [remember, setRemember] = useState(false);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    onJoin(nickname.trim(), remember);
  };

  return (
    <main className="stage" data-state="waiting">
      <section className="panel">
        <h1>Como você quer aparecer?</h1>
        <form className="join" onSubmit={submit}>
          <input
            className="text-input"
            aria-label="Apelido"
            placeholder="Apelido"
            maxLength={32}
            autoFocus
            value={nickname}
            onChange={(e) => setNickname(e.currentTarget.value)}
          />
          <label className="check">
            <input type="checkbox" checked={remember} onChange={(e) => setRemember(e.currentTarget.checked)} />
            Lembrar neste navegador
          </label>
          <div className="join-actions">
            <button className="btn btn-primary btn-big" type="submit">
              Entrar
            </button>
            <button className="btn btn-ghost btn-big" type="button" onClick={() => onJoin("", remember)}>
              Continuar como visitante
            </button>
          </div>
        </form>
        <p className="hint">
          O apelido aparece para as pessoas desta sala. Dá para mudar depois, no ícone de olho.{" "}
          <a className="link-btn" href="/privacidade" target="_blank" rel="noreferrer">
            Privacidade
          </a>
        </p>
      </section>
    </main>
  );
}

function ViewerRoom({ roomId, initialName }: { roomId: string; initialName: string }) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const viewer = useViewer(roomId, videoRef, initialName);
  const [toast, showToast] = useToast();
  const stageRef = useRef<HTMLElement | null>(null);
  const [watchersOpen, setWatchersOpen] = useState(false);
  const [routeOpen, setRouteOpen] = useState(false);
  const hudHidden = useAutoHideHud(stageRef, viewer.status === "live", watchersOpen || routeOpen);
  const turn = useTurn(zoomPhase(viewer.status));
  const zoom = useZoom(stageRef, videoRef, zoomPhase(viewer.status), turn.turned);
  const videoClass =
    viewer.status === "live"
      ? `zoomable${zoom.zoomed ? " is-zoomed" : ""}${zoom.dragging ? " is-dragging" : ""}`
      : undefined;

  const copy = async () => {
    const ok = await copyText(`${window.location.origin}/s/${roomId}`);
    showToast(ok ? "Link copiado." : "Não foi possível copiar. Selecione o endereço na barra.");
  };

  const fullscreen = () => {
    // The page, not the player: a full screen element could not be turned.
    const page = document.documentElement;
    const video = videoRef.current as (HTMLVideoElement & { webkitEnterFullscreen?: () => void }) | null;
    if (document.fullscreenElement) {
      void document.exitFullscreen();
    } else if (page.requestFullscreen) {
      void page.requestFullscreen();
    } else if (video?.webkitEnterFullscreen) {
      video.webkitEnterFullscreen();
    }
  };

  const state =
    viewer.status === "live"
      ? "live"
      : viewer.status === "joining" || viewer.status === "connecting"
        ? "connecting"
        : viewer.status;

  return (
    <>
      <main
        ref={stageRef}
        className={`stage${hudHidden ? " hud-hidden" : ""}${turn.turned ? " turned" : ""}`}
        data-state={state}
      >
        <video
          ref={videoRef}
          id="video"
          autoPlay
          playsInline
          className={videoClass}
          style={{ transform: zoomTransform(zoom.view) }}
        />

        {viewer.status === "connecting" && (
          <div className="connecting">
            <span className="spinner" aria-hidden="true" />
            <span>Conectando…</span>
          </div>
        )}

        {viewer.status === "joining" && (
          <div className="connecting">
            <span className="spinner" aria-hidden="true" />
            <span>Entrando na live de {viewer.hostName}</span>
          </div>
        )}

        {viewer.status === "waiting" && (
          <section className="panel">
            <div className="pulse" aria-hidden="true" />
            <h1>Aguardando {viewer.hostName} começar a transmitir</h1>
            <p className="lead">Deixe esta aba aberta. A transmissão aparece aqui sozinha.</p>
          </section>
        )}

        {viewer.status === "ended" && (
          <section className="panel">
            <h1>A transmissão acabou</h1>
            <p className="lead">Se {viewer.hostName} voltar a transmitir, aparece aqui.</p>
          </section>
        )}

        {viewer.status === "error" && (
          <section className="panel">
            <h1>Não foi possível entrar</h1>
            <p className="lead">{viewer.error}</p>
            <button className="btn btn-ghost" type="button" onClick={viewer.retry}>
              Tentar de novo
            </button>
          </section>
        )}

        {viewer.status === "live" && (
          <div className="hud">
            <div className="hud-left">
              <span className="live-badge">Ao vivo</span>
              <span className="hud-name">Live de {viewer.hostName}</span>
              <span aria-hidden="true">·</span>
              <RouteIndicator route={viewer.route} onOpenChange={setRouteOpen} />
              <Watchers
                viewers={viewer.viewers}
                you={viewer.you}
                name={viewer.name}
                onName={viewer.setName}
                remember={viewer.remember}
                onRemember={viewer.setRemember}
                open={watchersOpen}
                onToggle={() => setWatchersOpen((o) => !o)}
                onClose={() => setWatchersOpen(false)}
              />
            </div>
            <div className="hud-right">
              {zoom.zoomed && (
                <button className="btn btn-ghost" type="button" onClick={zoom.reset} title="Voltar ao tamanho normal (tecla 0)">
                  {zoomLabel(zoom.view)} · Redefinir
                </button>
              )}
              {turn.available && (
                <button className="btn btn-ghost" type="button" aria-pressed={turn.turned} onClick={turn.toggle}>
                  Girar
                </button>
              )}
              <button className="btn btn-ghost" type="button" onClick={copy}>
                Copiar link
              </button>
              {viewer.hasAudio && (
                <Volume
                  volume={viewer.volume}
                  muted={viewer.muted}
                  onVolume={viewer.setVolume}
                  onMute={viewer.mute}
                  onUnmute={viewer.unmute}
                />
              )}
              {!turn.turned && (
                <button className="btn btn-ghost hide-on-phone" type="button" onClick={fullscreen}>
                  Tela cheia
                </button>
              )}
            </div>
          </div>
        )}
        {/* Inside the player, so that it turns with it. */}
        <Toast message={toast} />
      </main>
    </>
  );
}

const ROUTES: Record<Route, { label: string; note: string }> = {
  connecting: { label: "Conectando…", note: "A conexão com a transmissão ainda está sendo feita." },
  direct: {
    label: "P2P",
    note: "O vídeo chega direto de quem transmite até você, sem passar por um servidor de retransmissão."
  },
  cloudflare: {
    label: "Via Cloudflare",
    note: "O vídeo passa pela retransmissão da Cloudflare, usada quando a conexão direta não é possível."
  },
  relay: {
    label: "Via retransmissão",
    note: "O vídeo passa por um servidor de retransmissão, usado quando a conexão direta não é possível."
  },
  unknown: { label: "Não identificado", note: "O navegador não informou por onde o vídeo está chegando." }
};

/** The way the video is reaching this person. The explanation opens on hover, click or tap. */
function RouteIndicator({ route, onOpenChange }: { route: Route; onOpenChange: (open: boolean) => void }) {
  const [pinned, setPinned] = useState(false);
  const [hovered, setHovered] = useState(false);
  const buttonRef = useRef<HTMLButtonElement | null>(null);
  const open = pinned || hovered;

  useEffect(() => {
    onOpenChange(open);
    return () => onOpenChange(false);
  }, [open, onOpenChange]);

  useEffect(() => {
    if (!open) return;
    const close = () => {
      setPinned(false);
      setHovered(false);
    };
    const onDown = (e: PointerEvent) => {
      if (!buttonRef.current?.contains(e.target as Node)) close();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  return (
    <>
      <button
        ref={buttonRef}
        className="route"
        type="button"
        aria-expanded={open}
        aria-describedby={open ? "route-note" : undefined}
        onClick={() => setPinned((was) => !was)}
        onPointerEnter={(e) => e.pointerType === "mouse" && setHovered(true)}
        onPointerLeave={(e) => e.pointerType === "mouse" && setHovered(false)}
      >
        {ROUTES[route].label}
      </button>
      {open && (
        <p className="popover popover-hud popover-hud-left route-note" id="route-note" role="tooltip">
          {ROUTES[route].note}
        </p>
      )}
    </>
  );
}

// ---------------------------------------------------------------------------
// Shared chrome

interface VolumeProps {
  volume: number;
  muted: boolean;
  onVolume: (volume: number) => void;
  onMute: () => void;
  onUnmute: () => void;
}

/** Speaker button that toggles mute, next to a slider for the level. */
function Volume({ volume, muted, onVolume, onMute, onUnmute }: VolumeProps) {
  const silent = muted || volume === 0;
  const level = silent ? 0 : volume;
  // iOS ignores element volume (it always reads back 1), so a slider there would do nothing.
  const [adjustable, setAdjustable] = useState(false);
  useEffect(() => {
    const probe = document.createElement("audio");
    probe.volume = 0.5;
    setAdjustable(probe.volume === 0.5);
  }, []);
  const toggle = () => {
    if (!silent) onMute();
    else if (volume === 0) onVolume(1);
    else onUnmute();
  };
  // Dragging sticks to 100%; arrow keys still step through it.
  const dragging = useRef(false);
  const change = (next: number) => onVolume(dragging.current && Math.abs(next - 1) <= 0.04 ? 1 : next);
  const percent = `${Math.round(level * 100)}%`;
  return (
    <div className="volume">
      <button
        className="btn btn-ghost btn-icon"
        type="button"
        onClick={toggle}
        aria-label={silent ? "Ativar o som" : "Silenciar"}
        title={silent ? "Ativar o som" : "Silenciar"}
      >
        {silent ? <SpeakerMutedIcon /> : <SpeakerIcon />}
      </button>
      {adjustable && (
        <>
          <span className="volume-range hide-on-phone">
            <input
              className="volume-slider"
              type="range"
              min={0}
              max={MAX_VOLUME}
              step={0.01}
              value={level}
              onChange={(e) => change(Number(e.target.value))}
              onPointerDown={() => (dragging.current = true)}
              onPointerUp={() => (dragging.current = false)}
              onPointerCancel={() => (dragging.current = false)}
              aria-label="Volume"
              aria-valuetext={percent}
              style={{ "--level": `${(level / MAX_VOLUME) * 100}%` } as React.CSSProperties}
            />
          </span>
          <span className={`volume-value hide-on-phone${level > 1 ? " is-boosted" : ""}`} aria-hidden="true">
            {percent}
          </span>
        </>
      )}
    </div>
  );
}

interface WatchersProps {
  viewers: Viewer[];
  you: string | null;
  name: string;
  onName: (name: string) => void;
  /** Only for those watching: whether this browser keeps the nickname. */
  remember?: boolean;
  onRemember?: (remember: boolean) => void;
  open: boolean;
  onToggle: () => void;
  onClose: () => void;
}

/** "N watching" pill with the list of names, sitting in the HUD like Discord's stream bar. */
function Watchers({ viewers, you, name, onName, remember, onRemember, open, onToggle, onClose }: WatchersProps) {
  const popoverRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (!popoverRef.current?.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open, onClose]);

  return (
    <>
      <button
        className={`pill${viewers.length > 0 ? " is-live" : ""}`}
        type="button"
        aria-haspopup="true"
        aria-expanded={open}
        aria-label={`${viewers.length} assistindo`}
        onPointerDown={(e) => e.stopPropagation()}
        onClick={onToggle}
      >
        <EyeIcon />
        <span>{viewers.length}</span>
      </button>
      {open && (
        <div className="popover popover-hud popover-hud-left" ref={popoverRef}>
          <div className="popover-title">Assistindo</div>
          <ul>
            {viewers.length === 0 && <li className="empty">Ninguém ainda</li>}
            {viewers.map((v) => (
              <li key={v.id}>
                <span className="avatar">{v.name.slice(0, 1).toUpperCase()}</span>
                <span>
                  {v.name}
                  {v.id === you ? " (você)" : ""}
                </span>
              </li>
            ))}
          </ul>
          <label className="popover-you">
            <span>{you ? "Seu apelido" : "Nome"}</span>
            <input
              maxLength={32}
              defaultValue={name}
              placeholder={you ? "Visitante" : "Seu nome"}
              onBlur={(e) => onName(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") e.currentTarget.blur();
              }}
            />
          </label>
          {onRemember && (
            <label className="check popover-remember">
              <input type="checkbox" checked={remember} onChange={(e) => onRemember(e.currentTarget.checked)} />
              Lembrar neste navegador
            </label>
          )}
        </div>
      )}
    </>
  );
}

function Toast({ message }: { message: string | null }) {
  return (
    <div className={`toast${message ? " is-visible" : ""}`} role="status" aria-live="polite">
      {message}
    </div>
  );
}

function useToast(): [string | null, (message: string) => void] {
  const [message, setMessage] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const show = useCallback((next: string) => {
    setMessage(next);
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setMessage(null), 2600);
  }, []);
  return [message, show];
}

/** Hides the bottom bar after the pointer rests, like a video player. */
function useAutoHideHud(stageRef: React.RefObject<HTMLElement | null>, active: boolean, pinned = false): boolean {
  const [hidden, setHidden] = useState(false);
  useEffect(() => {
    const stage = stageRef.current;
    if (!active || !stage || pinned) {
      setHidden(false);
      return;
    }
    let timer: ReturnType<typeof setTimeout> | null = null;
    const wake = () => {
      setHidden(false);
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => setHidden(true), 2500);
    };
    wake();
    stage.addEventListener("pointermove", wake);
    stage.addEventListener("pointerdown", wake);
    return () => {
      if (timer) clearTimeout(timer);
      stage.removeEventListener("pointermove", wake);
      stage.removeEventListener("pointerdown", wake);
    };
  }, [active, pinned, stageRef]);
  return hidden;
}

async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

function ScreenIcon(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="40" height="40" aria-hidden="true">
      <path
        fill="currentColor"
        d="M4 4h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2h-5v2h3v2H6v-2h3v-2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zm0 2v10h16V6H4zm6 2.5 5 2.5-5 2.5v-5z"
      />
    </svg>
  );
}

function EyeIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path
        fill="currentColor"
        d="M12 5c-5 0-9 4.2-10.5 7 1.5 2.8 5.5 7 10.5 7s9-4.2 10.5-7C21 9.2 17 5 12 5zm0 11.5a4.5 4.5 0 1 1 0-9 4.5 4.5 0 0 1 0 9zm0-7a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z"
      />
    </svg>
  );
}

function SwitchIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path
        fill="currentColor"
        d="M7 7h9V4l4 4-4 4V9H7V7zm10 10H8v3l-4-4 4-4v3h9v2z"
      />
    </svg>
  );
}

function GearIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path
        fill="currentColor"
        d="M19.4 13a7.6 7.6 0 0 0 0-2l2.1-1.6-2-3.5-2.5 1a7.7 7.7 0 0 0-1.7-1L15 3H9l-.3 2.9a7.7 7.7 0 0 0-1.7 1l-2.5-1-2 3.5L4.6 11a7.6 7.6 0 0 0 0 2l-2.1 1.6 2 3.5 2.5-1a7.7 7.7 0 0 0 1.7 1L9 21h6l.3-2.9a7.7 7.7 0 0 0 1.7-1l2.5 1 2-3.5L19.4 13zM12 15.5a3.5 3.5 0 1 1 0-7 3.5 3.5 0 0 1 0 7z"
      />
    </svg>
  );
}

function SpeakerIcon() {
  return (
    <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
      <path fill="currentColor" d="M3 9v6h4l5 5V4L7 9H3zm13.5 3A4.5 4.5 0 0 0 14 8v8a4.5 4.5 0 0 0 2.5-4z" />
    </svg>
  );
}

function SpeakerMutedIcon() {
  return (
    <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
      <path
        fill="currentColor"
        d="M3 9v6h4l5 5V4L7 9H3zm12.6.2 1.4-1.4 2.1 2.1 2.1-2.1 1.4 1.4-2.1 2.1 2.1 2.1-1.4 1.4-2.1-2.1-2.1 2.1-1.4-1.4 2.1-2.1-2.1-2.1z"
      />
    </svg>
  );
}
