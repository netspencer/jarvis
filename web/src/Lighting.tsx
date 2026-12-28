import { useState } from 'react';
import type { RunCommand } from './types';

export function Lighting({ name, runCommand }: { name: string; runCommand: RunCommand }) {
  const [sceneBusy, setSceneBusy] = useState(false);
  const handleActivateScene = async () => {
    setSceneBusy(true);
    await runCommand('home.activate_scene', { scene_name: name });
    setSceneBusy(false);
  };

  return (
    <section className="card home-card" data-testid="home-scene-section">
      <div className="section-header">
        <h2>Home Lighting</h2>
        <span className="pill pill-info">Configured</span>
      </div>
      <div className="home-scene-row">
        <p className="muted">
          Activate the approved household scene on your Home Assistant hub.
        </p>
        <button
          type="button"
          className="btn btn-primary"
          disabled={sceneBusy}
          onClick={() => void handleActivateScene()}
          data-testid="home-scene-btn"
        >
          {sceneBusy ? 'Activating…' : `Activate "${name}"`}
        </button>
      </div>
    </section>
  );
}
