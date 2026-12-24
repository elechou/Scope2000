use eframe::egui;

use crate::app::ScopeApp;
use crate::wave::pane::{PaneKind, ViewPane};

impl ScopeApp {
    pub(in crate::app) fn add_pane(&mut self, kind: PaneKind) -> egui_tiles::TileId {
        let number = Self::next_pane_number(&self.viewport.tree.tiles, kind);
        let name = format!("{} {}", kind.label(), number);
        let id = self
            .viewport
            .tree
            .tiles
            .insert_pane(ViewPane::new(name, kind));
        let added = if let Some(root_id) = self.viewport.tree.root {
            if let Some(egui_tiles::Tile::Container(container)) =
                self.viewport.tree.tiles.get_mut(root_id)
            {
                container.add_child(id);
                true
            } else {
                false
            }
        } else {
            false
        };
        if !added {
            let children = self.viewport.tree.root.into_iter().chain([id]).collect();
            let root = self.viewport.tree.tiles.insert_vertical_tile(children);
            self.viewport.tree.root = Some(root);
        }
        self.viewport
            .tree
            .make_active(|candidate, _| candidate == id);
        id
    }

    /// List `names` in the first empty Dataframe, or in a new one if there is
    /// none. Nothing happens without any names.
    pub(in crate::app) fn show_in_dataframe(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let empty = self
            .viewport
            .tree
            .tiles
            .iter()
            .filter(|(_, tile)| {
                matches!(tile, egui_tiles::Tile::Pane(pane)
                    if pane.kind == PaneKind::Dataframe && pane.series.is_empty())
            })
            .map(|(&id, _)| id)
            .min_by_key(|id| id.0);
        let id = empty.unwrap_or_else(|| self.add_pane(PaneKind::Dataframe));
        if let Some(egui_tiles::Tile::Pane(pane)) = self.viewport.tree.tiles.get_mut(id) {
            crate::wave::tiles::append_dataframe_vars(pane, names);
            pane.auto_arrange_dataframe();
        }
    }

    /// Back to the layout of a new project. The variables the Dataframes showed
    /// are kept, collected in its Dataframe.
    pub(in crate::app) fn reset_layout(&mut self) {
        let mut names = Vec::new();
        let mut tiles: Vec<_> = self.viewport.tree.tiles.iter().collect();
        tiles.sort_by_key(|(id, _)| id.0);
        for (_, tile) in tiles {
            if let egui_tiles::Tile::Pane(pane) = tile
                && pane.kind == PaneKind::Dataframe
            {
                names.extend(pane.series.iter().map(|series| series.var_name.clone()));
            }
        }
        self.viewport.reset_layout();
        self.inspector.history_panel.width = None;
        self.ui.pending_clear_dataframe = None;
        self.reset_text_import();
        self.show_in_dataframe(&names);
    }

    /// The "Add Variables from Text" window, opened from a Dataframe's
    /// Selection panel. Runs before the panels so an import is on screen in
    /// the same frame; the new rows are picked up by `poll_watch_reads`.
    pub(in crate::app) fn show_text_import_window(&mut self, ctx: &egui::Context) {
        if let Some(tile_id) = self.ui.text_import_request.take() {
            self.ui.text_import.open_for(tile_id);
        }
        if !self.project_policy().edit_variable_refs {
            self.ui.text_import.close();
        }
        let Some(imported) =
            self.ui
                .text_import
                .show(ctx, &mut self.viewport.tree, &self.inspector)
        else {
            return;
        };
        let noun = if imported.added == 1 {
            "variable"
        } else {
            "variables"
        };
        self.log.push(
            crate::console::LogLevel::Notice,
            format!(
                "Added {} {noun} to \"{}\" from text",
                imported.added, imported.pane_name
            ),
        );
    }

    /// Tile ids are only meaningful within one layout: close the window
    /// whenever the layout is replaced.
    pub(in crate::app) fn reset_text_import(&mut self) {
        self.ui.text_import_request = None;
        self.ui.text_import.close();
    }
}
