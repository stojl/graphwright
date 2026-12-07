use crate::ModelUi;
use egui::{Align, Button, Key, Layout, Modifiers, Response};
use graphwright_session::{
    ViewToken,
    core::{
        Error, Graph, KeyedList, ModelDefinition, ModuleCollection, ModuleEntry, ModuleId, Result,
    },
};

type Read<C, T, P> = for<'a> fn(&'a C, &P) -> Result<&'a KeyedList<T>>;
type Write<C, T, P> = for<'a> fn(&'a mut C, &P) -> Result<&'a mut KeyedList<T>>;

/// Explicit access to the writable source of a compiled collection. Both
/// accessors must point to the same list. Its keys, names and order must map
/// one-to-one to the compiled members, including after an edit.
pub struct ConfigCollection<C, T, P = String> {
    path: P,
    read: Read<C, T, P>,
    write: Write<C, T, P>,
}

impl<C, T, P> ConfigCollection<C, T, P> {
    pub fn new(path: P, read: Read<C, T, P>, write: Write<C, T, P>) -> Self {
        Self { path, read, write }
    }
}

impl<C, T, P: Clone> Clone for ConfigCollection<C, T, P> {
    fn clone(&self) -> Self {
        Self::new(self.path.clone(), self.read, self.write)
    }
}

/// A captured collection with structural actions for its checked source.
pub struct EditableCollection<'view, M: ModelDefinition, C, T, P> {
    collection: &'view ModuleCollection<C>,
    graph: Option<&'view Graph>,
    token: ViewToken,
    source: ConfigCollection<M::Config, T, P>,
    available: bool,
}

impl<'view, M: ModelDefinition> ModelUi<'_, '_, 'view, M> {
    /// Bind generic structural actions to an explicit writable source. Derived
    /// or filtered collections should use a domain command.
    pub fn collection<C, T, P>(
        &mut self,
        collection: &'view ModuleCollection<C>,
        source: ConfigCollection<M::Config, T, P>,
    ) -> EditableCollection<'view, M, C, T, P> {
        let scenario = self.view.scenario();
        let graph = scenario.graph();
        let checked_graph = collection.entries(graph).map(drop);
        let captured_graph = checked_graph.is_ok().then_some(graph);
        let checked = checked_graph.and_then(|_| {
            let list = (source.read)(scenario.config(), &source.path)?;
            check_source(graph, collection.module_id(), members(list))
        });
        let available = checked.is_ok();
        if let Err(error) = checked
            && !self
                .notice()
                .is_some_and(|notice| notice.error && notice.message == error.to_string())
        {
            self.reject(error);
        }
        EditableCollection {
            collection,
            graph: captured_graph,
            token: self.view.token(),
            source,
            available,
        }
    }
}

impl<'view, M: ModelDefinition, C, T, P> EditableCollection<'view, M, C, T, P> {
    /// Read entries in captured collection order without creating widgets or demand.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = ModuleEntry<'view, C>> + '_ {
        self.graph
            .into_iter()
            .flat_map(|graph| self.collection.entries(graph).expect("validated graph"))
    }

    /// Read a captured entry by stable key without creating widgets or demand.
    pub fn entry(&self, key: &str) -> Option<ModuleEntry<'view, C>> {
        self.graph
            .and_then(|graph| self.collection.entry(graph, key).expect("validated graph"))
    }
}

impl<'view, M, C, T, P> EditableCollection<'view, M, C, T, P>
where
    M: ModelDefinition,
    M::Config: Clone + Send + Sync + 'static,
    P: Clone + Send + 'static,
    T: Send + 'static,
{
    /// Configure the standard add button, entry headings, and structural controls.
    pub fn with_standard_controls<'label, N, F>(
        self,
        add_label: &'label str,
        name: N,
        value: F,
    ) -> CollectionEditor<'view, 'label, M, C, T, P, N, F>
    where
        N: FnOnce(&str) -> String + Clone + Send + 'static,
        F: Fn() -> T,
    {
        CollectionEditor {
            collection: self,
            add_label,
            name,
            value,
            empty_text: "No entries",
            move_hints: ["Move up.", "Move down."],
        }
    }

    pub fn add(&self, gw: &mut ModelUi<'_, '_, '_, M>, name: impl Into<String>, value: T) {
        let name = name.into();
        self.stage(gw, move |list| list.add(name, value).map(drop));
    }

    /// Show an add control, allowing an application to name the entry when its
    /// stable key is allocated and to supply construction defaults.
    pub fn add_button(
        &self,
        gw: &mut ModelUi<'_, '_, '_, M>,
        label: &str,
        name: impl FnOnce(&str) -> String + Send + 'static,
        value: impl FnOnce() -> T,
    ) -> Response {
        let response = gw.ui.add_enabled(self.available, Button::new(label));
        if response.clicked() {
            let value = value();
            self.stage(gw, move |list| list.add_named(name, value).map(drop));
        }
        response
    }

    /// Run custom content in each entry's stable scope with its structural actions.
    pub fn for_each_entry(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        mut render: impl FnMut(
            &mut ModelUi<'_, '_, 'view, M>,
            ModuleEntry<'view, C>,
            EntryActions<'_, M>,
        ),
    ) {
        if self.matches_view(gw) {
            for entry in self.entries() {
                self.render_entry(gw, entry, &mut render);
            }
        }
    }

    /// Run custom content in one entry's stable widget scope and return its result.
    ///
    /// An absent key returns `None` without creating a scope. A different
    /// view token rejects the render through the command notice.
    /// Use distinct parent UI IDs to show the same entry in multiple places.
    pub fn with_entry<R>(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        key: &str,
        render: impl FnOnce(
            &mut ModelUi<'_, '_, 'view, M>,
            ModuleEntry<'view, C>,
            EntryActions<'_, M>,
        ) -> R,
    ) -> Option<R> {
        if !self.matches_view(gw) {
            return None;
        }
        let entry = self.entry(key)?;
        Some(self.render_entry(gw, entry, render))
    }

    fn render_entry<R>(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        entry: ModuleEntry<'view, C>,
        render: impl FnOnce(
            &mut ModelUi<'_, '_, 'view, M>,
            ModuleEntry<'view, C>,
            EntryActions<'_, M>,
        ) -> R,
    ) -> R {
        let actions = EntryActions {
            source: self,
            key: entry.key(),
            position: entry.position(),
            len: self.collection.len(),
            available: self.available,
        };
        gw.scope(entry.module_id(), |gw| render(gw, entry, actions))
    }

    fn matches_view(&self, gw: &mut ModelUi<'_, '_, '_, M>) -> bool {
        if self.token != gw.view().token() {
            gw.reject(Error::Conflict(
                "The collection view has changed. Try the action again.".into(),
            ));
            return false;
        }
        true
    }

    fn stage(
        &self,
        gw: &mut ModelUi<'_, '_, '_, M>,
        edit: impl FnOnce(&mut KeyedList<T>) -> Result<()> + Send + 'static,
    ) {
        if !self.matches_view(gw) || !self.available {
            return;
        }
        let source = self.source.clone();
        let candidate = self.source.clone();
        let id = self.collection.module_id().clone();
        gw.stage_commands(|commands| {
            commands.edit_config_checked(
                move |config| {
                    let list = (source.write)(config, &source.path)?;
                    edit(list)?;
                    Ok(list
                        .iter()
                        .map(|entry| entry.collection_key())
                        .collect::<Vec<_>>())
                },
                move |tx, expected| {
                    check_source(
                        tx.graph(),
                        &id,
                        expected
                            .iter()
                            .map(|key| (key.key.as_str(), key.name.as_str())),
                    )?;
                    let list = (candidate.read)(tx.config(), &candidate.path)?;
                    check_source(tx.graph(), &id, members(list))
                },
            )
        });
    }
}

/// Standard collection controls with application-defined entry contents.
///
/// Use [`show`](Self::show) for a complete presentation, or call
/// [`add_button`](Self::add_button) and [`show_entries`](Self::show_entries)
/// separately to place the add control in an enclosing heading.
pub struct CollectionEditor<'view, 'label, M: ModelDefinition, C, T, P, N, F> {
    collection: EditableCollection<'view, M, C, T, P>,
    add_label: &'label str,
    name: N,
    value: F,
    empty_text: &'label str,
    move_hints: [&'label str; 2],
}

impl<'view, 'label, M, C, T, P, N, F> CollectionEditor<'view, 'label, M, C, T, P, N, F>
where
    M: ModelDefinition,
    M::Config: Clone + Send + Sync + 'static,
    P: Clone + Send + 'static,
    T: Send + 'static,
    N: FnOnce(&str) -> String + Clone + Send + 'static,
    F: Fn() -> T,
{
    /// Set the message shown when the captured collection has no entries.
    pub fn empty_text(mut self, text: &'label str) -> Self {
        self.empty_text = text;
        self
    }

    /// Set hover hints for the up and down buttons.
    pub fn move_hints(mut self, up: &'label str, down: &'label str) -> Self {
        self.move_hints = [up, down];
        self
    }

    pub fn add_button(&self, gw: &mut ModelUi<'_, '_, '_, M>) -> Response {
        self.collection
            .add_button(gw, self.add_label, self.name.clone(), &self.value)
    }

    /// Show the add button followed by the entries or empty message.
    pub fn show(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        render: impl FnMut(&mut ModelUi<'_, '_, 'view, M>, ModuleEntry<'view, C>, EntryActions<'_, M>),
    ) {
        self.add_button(gw);
        self.show_entries(gw, render);
    }

    /// Show standard headings and structural buttons before each entry's
    /// custom content. The content runs in the entry's stable scope.
    pub fn show_entries(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        mut render: impl FnMut(
            &mut ModelUi<'_, '_, 'view, M>,
            ModuleEntry<'view, C>,
            EntryActions<'_, M>,
        ),
    ) {
        if self.collection.collection.is_empty() && self.collection.graph.is_some() {
            if self.collection.matches_view(gw) {
                gw.ui.weak(self.empty_text);
            }
            return;
        }
        self.collection.for_each_entry(gw, |gw, entry, actions| {
            self.entry_heading(gw, entry.name(), &actions);
            render(gw, entry, actions);
        });
    }

    /// Read entries in captured collection order without creating widgets or demand.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = ModuleEntry<'view, C>> + '_ {
        self.collection.entries()
    }

    /// Read a captured entry by stable key without creating widgets or demand.
    pub fn entry(&self, key: &str) -> Option<ModuleEntry<'view, C>> {
        self.collection.entry(key)
    }

    /// Show the standard heading and controls for one entry before rendering
    /// its custom content, using the same scope as [`show_entries`](Self::show_entries).
    ///
    /// Returns `None` on a missing key or rejected view. The caller handles
    /// selection and any empty state.
    pub fn show_entry<R>(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        key: &str,
        render: impl FnOnce(
            &mut ModelUi<'_, '_, 'view, M>,
            ModuleEntry<'view, C>,
            EntryActions<'_, M>,
        ) -> R,
    ) -> Option<R> {
        self.collection.with_entry(gw, key, |gw, entry, actions| {
            self.entry_heading(gw, entry.name(), &actions);
            render(gw, entry, actions)
        })
    }

    fn entry_heading(
        &self,
        gw: &mut ModelUi<'_, '_, 'view, M>,
        name: &str,
        actions: &EntryActions<'_, M>,
    ) {
        gw.ui.separator();
        gw.horizontal(|gw| {
            gw.ui.strong(name);
            gw.with_layout(Layout::right_to_left(Align::Center), |gw| {
                actions.remove_button(gw, "Remove");
                actions
                    .move_button(gw, "Down", 1)
                    .on_hover_text(self.move_hints[1]);
                actions
                    .move_button(gw, "Up", -1)
                    .on_hover_text(self.move_hints[0]);
            });
        });
    }
}

enum EntryEdit {
    Move(isize),
    Remove,
    Rename(String),
}

trait EntrySource<M: ModelDefinition> {
    fn stage_entry(&self, gw: &mut ModelUi<'_, '_, '_, M>, key: &str, edit: EntryEdit);
}

impl<M, C, T, P> EntrySource<M> for EditableCollection<'_, M, C, T, P>
where
    M: ModelDefinition,
    M::Config: Clone + Send + Sync + 'static,
    P: Clone + Send + 'static,
    T: Send + 'static,
{
    fn stage_entry(&self, gw: &mut ModelUi<'_, '_, '_, M>, key: &str, edit: EntryEdit) {
        let key = key.to_owned();
        self.stage(gw, move |list| match edit {
            EntryEdit::Move(offset) => list.move_by(&key, offset),
            EntryEdit::Remove => list.remove(&key).map(drop),
            EntryEdit::Rename(name) => list.rename(&key, name),
        });
    }
}

/// Structural actions for one captured entry, addressed by its stable key.
pub struct EntryActions<'a, M: ModelDefinition> {
    source: &'a dyn EntrySource<M>,
    key: &'a str,
    position: usize,
    len: usize,
    available: bool,
}

impl<M: ModelDefinition> EntryActions<'_, M> {
    /// Check a movement offset in the full captured collection order.
    pub fn can_move(&self, offset: isize) -> bool {
        self.available
            && self
                .position
                .checked_add_signed(offset)
                .is_some_and(|index| index < self.len)
    }

    /// Stage Alt+Up or Alt+Down only while the supplied editor has focus.
    /// Shortcuts at a movement boundary are left available to egui.
    pub fn reorder_on_focus(&self, gw: &mut ModelUi<'_, '_, '_, M>, editor: Option<&Response>) {
        if editor.is_some_and(Response::has_focus) {
            for (key, offset) in [(Key::ArrowUp, -1), (Key::ArrowDown, 1)] {
                if self.can_move(offset)
                    && gw
                        .ui
                        .input_mut(|input| input.consume_key(Modifiers::ALT, key))
                {
                    self.move_by(gw, offset);
                }
            }
        }
    }

    pub fn move_by(&self, gw: &mut ModelUi<'_, '_, '_, M>, offset: isize) {
        self.source
            .stage_entry(gw, self.key, EntryEdit::Move(offset));
    }

    pub fn remove(&self, gw: &mut ModelUi<'_, '_, '_, M>) {
        self.source.stage_entry(gw, self.key, EntryEdit::Remove);
    }

    pub fn rename(&self, gw: &mut ModelUi<'_, '_, '_, M>, name: impl Into<String>) {
        self.source
            .stage_entry(gw, self.key, EntryEdit::Rename(name.into()));
    }

    pub fn move_button(
        &self,
        gw: &mut ModelUi<'_, '_, '_, M>,
        label: &str,
        offset: isize,
    ) -> Response {
        let response = gw.ui.add_enabled(self.can_move(offset), Button::new(label));
        if response.clicked() {
            self.move_by(gw, offset);
        }
        response
    }

    pub fn remove_button(&self, gw: &mut ModelUi<'_, '_, '_, M>, label: &str) -> Response {
        let response = gw
            .ui
            .add_enabled(self.available, Button::new(label).small());
        if response.clicked() {
            self.remove(gw);
        }
        response
    }
}

fn members<T>(list: &KeyedList<T>) -> impl Iterator<Item = (&str, &str)> {
    list.iter().map(|entry| (entry.key(), entry.name()))
}

fn check_source<'a>(
    graph: &'a Graph,
    collection: &ModuleId,
    source: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<()> {
    let description = graph.inspect_module(collection)?;
    if let Some(members) = &description.members {
        let compiled = members.iter().map(|id| {
            let member = &graph.description().modules[id];
            (member.local_key.as_str(), member.name.as_str())
        });
        if compiled.eq(source) {
            return Ok(());
        }
    }
    Err(Error::Conflict(format!(
        "The configuration source does not match {}.",
        description.path
    )))
}
