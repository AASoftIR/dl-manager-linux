//! Live speed chart drawn with cairo. Redraws only when a new sample lands.

use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

const SAMPLES: usize = 120;

#[derive(Clone)]
pub struct SpeedChart {
    pub widget: gtk::DrawingArea,
    data: Rc<RefCell<VecDeque<f64>>>,
}

impl SpeedChart {
    pub fn new() -> Self {
        let data: Rc<RefCell<VecDeque<f64>>> = Rc::new(RefCell::new(VecDeque::with_capacity(SAMPLES)));
        let widget = gtk::DrawingArea::builder().content_height(96).hexpand(true).build();
        widget.add_css_class("ft-chart-card");
        let d = data.clone();
        widget.set_draw_func(move |w, cr, width, height| {
            let data = d.borrow();
            let (w_f, h_f) = (width as f64, height as f64);
            let color = w.color();
            let (r, g, b) = (color.red() as f64, color.green() as f64, color.blue() as f64);

            // grid lines
            cr.set_line_width(1.0);
            for i in 1..4 {
                let y = (h_f / 4.0 * i as f64).round() + 0.5;
                cr.set_source_rgba(r, g, b, 0.06);
                cr.move_to(8.0, y);
                cr.line_to(w_f - 8.0, y);
                let _ = cr.stroke();
            }
            if data.len() < 2 {
                cr.set_source_rgba(r, g, b, 0.35);
                cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
                cr.set_font_size(12.0);
                let text = "Waiting for transfers…";
                if let Ok(ext) = cr.text_extents(text) {
                    cr.move_to((w_f - ext.width()) / 2.0, h_f / 2.0 + 4.0);
                    let _ = cr.show_text(text);
                }
                return;
            }
            let max = data.iter().cloned().fold(1.0_f64, f64::max) * 1.15;
            let pad = 8.0;
            let step = (w_f - pad * 2.0) / (SAMPLES - 1) as f64;
            let n = data.len();
            let x_at = |i: usize| pad + (SAMPLES - n + i) as f64 * step;
            let y_at = |v: f64| h_f - pad - (v / max) * (h_f - pad * 2.0);

            // area fill (gradient)
            let grad = cairo::LinearGradient::new(0.0, 0.0, 0.0, h_f);
            grad.add_color_stop_rgba(0.0, 0.23, 0.51, 0.96, 0.45);
            grad.add_color_stop_rgba(1.0, 0.13, 0.83, 0.93, 0.02);
            cr.move_to(x_at(0), h_f - pad);
            for (i, v) in data.iter().enumerate() {
                cr.line_to(x_at(i), y_at(*v));
            }
            cr.line_to(x_at(n - 1), h_f - pad);
            cr.close_path();
            let _ = cr.set_source(&grad);
            let _ = cr.fill();

            // line
            cr.set_line_width(2.0);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_source_rgba(0.23, 0.51, 0.96, 1.0);
            for (i, v) in data.iter().enumerate() {
                if i == 0 {
                    cr.move_to(x_at(i), y_at(*v));
                } else {
                    cr.line_to(x_at(i), y_at(*v));
                }
            }
            let _ = cr.stroke();

            // current value dot + label
            let last = *data.back().unwrap_or(&0.0);
            cr.arc(x_at(n - 1), y_at(last), 3.5, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(0.13, 0.83, 0.93, 1.0);
            let _ = cr.fill();
            cr.set_source_rgba(r, g, b, 0.55);
            cr.set_font_size(11.0);
            let label = format!("peak {}", crate::util::format_speed(max / 1.15));
            cr.move_to(pad + 4.0, pad + 10.0);
            let _ = cr.show_text(&label);
        });
        Self { widget, data }
    }

    pub fn push(&self, v: f64) {
        {
            let mut d = self.data.borrow_mut();
            if d.len() >= SAMPLES {
                d.pop_front();
            }
            d.push_back(v.max(0.0));
        }
        if self.widget.is_mapped() {
            self.widget.queue_draw();
        }
    }

    pub fn has_data(&self) -> bool {
        self.data.borrow().len() > 1
    }
}
