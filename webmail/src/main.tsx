import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { BrowserRouter } from 'react-router-dom';
import { App } from './App';
import { currentMailbox } from './mailbox';
import './index.css';

// The owner's Segoe UI files (fonts.css) only when the server has them: no failing font requests otherwise.
if (document.querySelector('meta[name="exmail-fonts"]')) void import('./fonts.css');

const root = document.getElementById('root');
if (root) {
  createRoot(root).render(
    <StrictMode>
      <BrowserRouter basename={currentMailbox.base}>
        <App />
      </BrowserRouter>
    </StrictMode>,
  );
}
