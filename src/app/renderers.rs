//! The renderers the app's tabs draw with: one for each font size and scale in use.

use std::cell::RefCell;
use std::rc::Rc;

use termy::config::Config;
use termy::render::Renderer;

/// What a renderer is for: a font size and a scale, as bits so that they can be
/// compared.
type Key = (u32, u64);

/// A renderer for each font size and scale in use, made when one is asked for.
pub struct Renderers {
    /// What renderers made from now on are made for: font sizes other than the
    /// config's come from zooming.
    config: RefCell<Rc<Config>>,
    made: RefCell<Vec<(Key, Rc<RefCell<Renderer>>)>>,
    /// How many were made after the first.
    #[cfg(test)]
    making: std::cell::Cell<usize>,
}

impl Renderers {
    /// `first` is the renderer for the config's font size at `scale`.
    pub fn new(config: Rc<Config>, first: Renderer, scale: f64) -> Renderers {
        let key = (config.font.size.to_bits(), scale.to_bits());
        Renderers {
            config: RefCell::new(config),
            made: RefCell::new(vec![(key, Rc::new(RefCell::new(first)))]),
            #[cfg(test)]
            making: std::cell::Cell::new(0),
        }
    }

    /// The renderer for `font_size` at `scale` pixels a point, made when there is
    /// none. Those no tab holds are dropped then: a renderer keeps its glyphs on
    /// the GPU.
    pub fn get(&self, font_size: f32, scale: f64) -> Result<Rc<RefCell<Renderer>>, String> {
        let key = (font_size.to_bits(), scale.to_bits());
        let mut made = self.made.borrow_mut();
        made.retain(|(made_for, renderer)| *made_for == key || Rc::strong_count(renderer) > 1);
        if let Some((_, renderer)) = made.iter().find(|(made_for, _)| *made_for == key) {
            return Ok(Rc::clone(renderer));
        }
        let mut config = (**self.config.borrow()).clone();
        config.font.size = font_size;
        // The font, if it is not the one asked for, was said when the first was made.
        let (renderer, _) = Renderer::new(&config, scale as f32)?;
        let renderer = Rc::new(RefCell::new(renderer));
        made.push((key, Rc::clone(&renderer)));
        #[cfg(test)]
        self.making.set(self.making.get() + 1);
        Ok(renderer)
    }

    /// Takes another config whose font and padding are those of this one: the
    /// renderers made have its colors, and those made from now on all of it.
    pub fn set_config(&self, config: Rc<Config>) {
        for (_, renderer) in self.made.borrow().iter() {
            renderer.borrow_mut().set_colors(&config.colors);
        }
        *self.config.borrow_mut() = config;
    }

    #[cfg(test)]
    fn kept(&self) -> usize {
        self.made.borrow().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let mut config = Config::default();
        config.font.family = "Menlo".into();
        config.font.style = "Regular".into();
        config.font.fallback.clear();
        config
    }

    #[test]
    fn a_renderer_is_made_once_for_a_size_and_scale_and_let_go_when_unheld() {
        let config = Rc::new(config());
        let (first, _) = Renderer::new(&config, 1.0).unwrap();
        let renderers = Renderers::new(Rc::clone(&config), first, 1.0);
        // The first is handed out, not made again, though only the renderers hold it.
        let held = renderers.get(config.font.size, 1.0).unwrap();
        assert_eq!(renderers.making.get(), 0);
        assert!(Rc::ptr_eq(
            &held,
            &renderers.get(config.font.size, 1.0).unwrap()
        ));
        assert_eq!(renderers.kept(), 1);

        let retina = renderers.get(config.font.size, 2.0).unwrap();
        assert!(!Rc::ptr_eq(&held, &retina));
        let (one, two) = (held.borrow().geometry(), retina.borrow().geometry());
        assert!(two.cell.1 > one.cell.1 + one.cell.1 / 2, "{one:?} {two:?}");
        let bigger = renderers.get(config.font.size + 4.0, 1.0).unwrap();
        assert!(bigger.borrow().geometry().cell.1 > one.cell.1);
        assert_eq!((renderers.kept(), renderers.making.get()), (3, 2));

        // Held by nobody but the renderers, two go when another is asked for.
        drop((retina, bigger));
        assert!(Rc::ptr_eq(
            &held,
            &renderers.get(config.font.size, 1.0).unwrap()
        ));
        assert_eq!(renderers.kept(), 1);
    }
}
