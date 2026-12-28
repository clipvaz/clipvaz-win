import gsap from 'gsap';
import { ScrollTrigger } from 'gsap/ScrollTrigger';
import Lenis from 'lenis';
import { PREVIEW_SLIDES } from '../data/showcase';

gsap.registerPlugin(ScrollTrigger);

const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
let lenis: Lenis | null = null;

function smoothScrollTo(target: HTMLElement, offset = -72) {
  if (lenis) {
    lenis.scrollTo(target, { offset });
  } else {
    const top = target.getBoundingClientRect().top + window.scrollY + offset;
    window.scrollTo({ top, behavior: prefersReducedMotion ? 'auto' : 'smooth' });
  }
}

function initSmoothScroll() {
  if (prefersReducedMotion) return;

  lenis = new Lenis({
    duration: 1.05,
    easing: (t) => Math.min(1, 1.001 - Math.pow(2, -10 * t)),
    smoothWheel: true,
    touchMultiplier: 1.35,
  });

  lenis.on('scroll', ScrollTrigger.update);
  gsap.ticker.add((time) => lenis?.raf(time * 1000));
  gsap.ticker.lagSmoothing(0);

  document.querySelectorAll<HTMLAnchorElement>('a[href^="#"]').forEach((anchor) => {
    anchor.addEventListener('click', (e) => {
      const id = anchor.getAttribute('href');
      if (!id || id === '#') return;
      const target = document.querySelector<HTMLElement>(id);
      if (!target) return;
      e.preventDefault();
      smoothScrollTo(target);
    });
  });
}

function initHeroMotion() {
  if (prefersReducedMotion) return;

  const tl = gsap.timeline({ defaults: { ease: 'expo.out' } });
  tl.from('[data-hero-lead]', { y: 18, opacity: 0, duration: 0.65 })
    .from('[data-hero-support]', { y: 12, opacity: 0, duration: 0.55, stagger: 0.06 }, 0.07)
    .from('[data-hero-cta]', { y: 10, opacity: 0, duration: 0.5 }, 0.13)
    .from('[data-hero-stage]', { y: 22, scale: 0.97, opacity: 0, duration: 0.72 }, 0.17)
    .from('[data-hero-decor]', { opacity: 0, duration: 0.5 }, 0.24);

  const shot = document.getElementById('hero-shot');
  if (shot) {
    gsap.fromTo(
      shot,
      { scale: 0.985, y: 0 },
      {
        scale: 1,
        y: -20,
        ease: 'none',
        scrollTrigger: {
          trigger: '#top',
          start: 'top top',
          end: 'bottom top',
          scrub: true,
        },
      },
    );
  }
}

function initHowItWorksAutoplay() {
  const section = document.getElementById('how-it-works');
  const beats = Array.from(document.querySelectorAll<HTMLElement>('[data-how-step]'));
  const scenes = Array.from(document.querySelectorAll<HTMLElement>('[data-how-img]'));
  const fixImgs = Array.from(document.querySelectorAll<HTMLImageElement>('[data-fix-img]'));
  const fixPills = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-fix-pill]'));
  if (!beats.length || !scenes.length) return;

  const STEP0_MS = 3200;
  const FIX_CHILD_MS = 2200; // Each of the 4 child fixes runs 2.2s -> Step 2 finishes only after WA Small PDF completes!
  const STEP2_MS = 3600;

  let current = 0;
  let fixIdx = 0;
  let paused = false;
  let timer: number | null = null;

  const clearTimer = () => {
    if (timer !== null) {
      window.clearTimeout(timer);
      timer = null;
    }
  };

  const setTopBarProgress = (stepIndex: number, fromScale: number, toScale: number, durationMs: number) => {
    beats.forEach((b, i) => {
      const fill = b.querySelector<HTMLElement>('.beat-bar-fill');
      b.classList.toggle('is-active', i === stepIndex);
      if (!fill) return;
      fill.style.transition = 'none';
      fill.style.animation = 'none';
      if (i !== stepIndex) {
        fill.style.transform = 'scaleX(0)';
        return;
      }
      fill.style.transform = `scaleX(${fromScale})`;
      if (!prefersReducedMotion && !paused && durationMs > 0) {
        void fill.offsetWidth;
        fill.style.transition = `transform ${durationMs}ms linear`;
        fill.style.transform = `scaleX(${toScale})`;
      } else {
        fill.style.transform = `scaleX(${toScale})`;
      }
    });
  };

  const runFixChild = (childIndex: number) => {
    clearTimer();
    const total = Math.max(1, fixImgs.length);
    fixIdx = Math.max(0, Math.min(total - 1, childIndex));

    fixImgs.forEach((img, i) => img.classList.toggle('is-shown', i === fixIdx));
    fixPills.forEach((pill, i) => {
      const active = i === fixIdx;
      pill.classList.toggle('is-active', active);
      pill.classList.toggle('is-done', i < fixIdx);
      const pFill = pill.querySelector<HTMLElement>('.callout-pill-fill');
      if (!pFill) return;
      pFill.style.transition = 'none';
      if (i < fixIdx) {
        pFill.style.transform = 'scaleX(1)';
      } else if (active) {
        pFill.style.transform = 'scaleX(0)';
        if (!prefersReducedMotion && !paused) {
          void pFill.offsetWidth;
          pFill.style.transition = `transform ${FIX_CHILD_MS}ms linear`;
          pFill.style.transform = 'scaleX(1)';
        } else {
          pFill.style.transform = 'scaleX(1)';
        }
      } else {
        pFill.style.transform = 'scaleX(0)';
      }
    });

    // Keep Step 2's top progress bar 100% locked to the active child slice [fixIdx/4 -> (fixIdx+1)/4]
    setTopBarProgress(1, fixIdx / total, (fixIdx + 1) / total, FIX_CHILD_MS);

    if (prefersReducedMotion || paused) return;

    timer = window.setTimeout(() => {
      if (fixIdx + 1 < total) {
        // Advance to next child tool (Blur -> Edit -> Strip ?utm -> WA Small PDF)
        runFixChild(fixIdx + 1);
      } else {
        // All 4 child fixes finished including WA Small PDF -> advance to Step 3 (Paste ready)!
        showStep(2);
      }
    }, FIX_CHILD_MS);
  };

  const showStep = (idx: number) => {
    clearTimer();
    current = idx % beats.length;
    scenes.forEach((scene, i) => {
      const match = i === current;
      scene.classList.toggle('is-shown', match);
      scene.setAttribute('aria-hidden', String(!match));
    });

    if (current === 1) {
      runFixChild(0);
      return;
    }

    const dur = current === 0 ? STEP0_MS : STEP2_MS;
    setTopBarProgress(current, 0, 1, dur);
    if (prefersReducedMotion || paused) return;

    timer = window.setTimeout(() => showStep(current + 1), dur);
  };

  beats.forEach((beat, idx) => {
    beat.addEventListener('click', () => showStep(idx));
  });

  fixPills.forEach((pill, idx) => {
    pill.addEventListener('click', () => {
      current = 1;
      scenes.forEach((scene, i) => {
        scene.classList.toggle('is-shown', i === 1);
        scene.setAttribute('aria-hidden', String(i !== 1));
      });
      runFixChild(idx);
    });
  });

  section?.addEventListener('pointerenter', () => {
    paused = true;
    clearTimer();
  });
  section?.addEventListener('pointerleave', () => {
    paused = false;
    if (current === 1) {
      runFixChild(fixIdx);
    } else {
      showStep(current);
    }
  });

  showStep(0);
}

function initVerticalScrollyShowcase() {
  const chapters = Array.from(document.querySelectorAll<HTMLElement>('[data-scrolly-idx]'));
  const layers = Array.from(document.querySelectorAll<HTMLElement>('[data-stage-layer]'));
  const dots = Array.from(document.querySelectorAll<HTMLElement>('[data-pdot]'));
  const captionEl = document.getElementById('scrolly-caption-text');

  if (!chapters.length || !layers.length) return;

  let activeIdx = 0;

  const activate = (idx: number) => {
    const clamped = Math.max(0, Math.min(chapters.length - 1, idx));
    if (clamped === activeIdx && chapters[clamped].classList.contains('is-active')) return;
    activeIdx = clamped;

    chapters.forEach((ch, i) => ch.classList.toggle('is-active', i === activeIdx));
    layers.forEach((layer, i) => {
      const match = i === activeIdx;
      layer.classList.toggle('is-active', match);
      layer.setAttribute('aria-hidden', String(!match));
    });
    dots.forEach((dot, i) => dot.classList.toggle('is-active', i === activeIdx));
    if (captionEl && PREVIEW_SLIDES[activeIdx]) {
      captionEl.textContent = PREVIEW_SLIDES[activeIdx].caption;
    }
  };

  chapters.forEach((chapter, idx) => {
    ScrollTrigger.create({
      trigger: chapter,
      start: 'top 54%',
      end: 'bottom 54%',
      onEnter: () => activate(idx),
      onEnterBack: () => activate(idx),
    });

    const selectChapter = () => {
      activate(idx);
      smoothScrollTo(chapter, -(window.innerHeight * 0.22));
    };

    chapter.addEventListener('click', selectChapter);
    chapter.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        selectChapter();
      }
    });
  });
}

function initParallaxAndReveals() {
  if (prefersReducedMotion) return;

  document.querySelectorAll<HTMLElement>('[data-parallax-shot]').forEach((shot) => {
    gsap.fromTo(
      shot,
      { y: 18 },
      {
        y: -18,
        ease: 'none',
        scrollTrigger: {
          trigger: shot,
          start: 'top bottom',
          end: 'bottom top',
          scrub: true,
        },
      },
    );
  });

  const revealTargets = Array.from(document.querySelectorAll<HTMLElement>('[data-reveal]'));
  const viewportBottom = window.innerHeight * 0.94;

  revealTargets.forEach((el) => {
    if (el.getBoundingClientRect().top <= viewportBottom) return;
    gsap.fromTo(
      el,
      { y: 18, opacity: 0 },
      {
        y: 0,
        opacity: 1,
        duration: 0.65,
        ease: 'expo.out',
        clearProps: 'transform,opacity',
        scrollTrigger: {
          trigger: el,
          start: 'top 90%',
          once: true,
        },
      },
    );
  });

  window.addEventListener('load', () => ScrollTrigger.refresh(), { once: true });
}

function initFeatureTabs() {
  const tabs = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-fgroup]'));
  const panels = Array.from(document.querySelectorAll<HTMLElement>('[data-fpanel]'));
  if (!tabs.length || !panels.length) return;

  tabs.forEach((tab) => {
    tab.addEventListener('click', () => {
      const target = tab.dataset.fgroup;
      tabs.forEach((t) => {
        const isCurrent = t === tab;
        t.classList.toggle('is-active', isCurrent);
        t.setAttribute('aria-selected', String(isCurrent));
      });
      panels.forEach((panel) => {
        const match = panel.dataset.fpanel === target;
        panel.classList.toggle('is-active', match);
        panel.hidden = !match;
      });
    });
  });
}

function boot() {
  initSmoothScroll();
  initHeroMotion();
  initHowItWorksAutoplay();
  initVerticalScrollyShowcase();
  initFeatureTabs();
  initParallaxAndReveals();
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', boot);
} else {
  boot();
}
