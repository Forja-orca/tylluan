// Test rojo de ronin-2 para U-UI-I18N-TEST (TL T6934): useT() debe re-renderizar a TODOS los consumidores montados al cambiar de idioma.
// Con la implementación actual de ronin-1 (useState local por instancia, sin contexto ni listener) este test FALLA; ronin-1 lo pondrá en verde.
import React from 'react';
import { describe, it, expect, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import { useT } from '../i18n';

function Changer() {
  const { setLang } = useT();
  return <button type="button" onClick={() => setLang('en')}>EN</button>;
}

function Viewer() {
  const { t } = useT();
  return <div data-testid="viewer">{t('app.tabs.overview')}</div>;
}

describe('U-UI-I18N-TEST (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('al cambiar el idioma con una pestaña montada, todas las pestañas se re-renderizan en el idioma nuevo', () => {
    render(<><Changer /><Viewer /></>);
    expect(screen.getByTestId('viewer')).toHaveTextContent('Estado y Salud');
    fireEvent.click(screen.getByText('EN'));
    expect(localStorage.getItem('tylluan-lang')).toBe('en');
    expect(screen.getByTestId('viewer')).toHaveTextContent('Status & Health');
  });
});
