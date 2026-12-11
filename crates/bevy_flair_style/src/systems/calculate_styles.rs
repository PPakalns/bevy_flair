use crate::components::{
    DependsOnMediaFeaturesFlags, EffectiveStyleSheet, NearestVarAncestor, RawInlineStyle,
    StyleActiveBlocks, StyleFlags, StyleMarkers, StyleVars, WindowMediaFeatures,
};
use crate::css_selector::style_data_unique_hashes;
use crate::custom_iterators::StyledChildren;
use crate::media_selector::MediaFeaturesProvider;
use crate::systems::parallel_dfs::{self, MIN_BATCH_SIZE};
use crate::{ColorScheme, StyleBlock, StyleResolver, StyleSheet, css_selector};
use bevy_asset::{AssetServer, Assets};
use bevy_camera::{NormalizedRenderTarget, RenderTarget};
use bevy_ecs::entity::EntityHashMap;
use bevy_ecs::entity::EntityHashSet;
use bevy_ecs::prelude::*;
use bevy_ecs::query::QueryData;
use bevy_ecs::system::SystemParam;
use bevy_tasks::{ComputeTaskPool, Scope};
use bevy_ui::{ComputedUiRenderTargetInfo, ComputedUiTargetCamera};
use bevy_window::PrimaryWindow;
use std::borrow::Borrow;
use tracing::{debug, error, trace, warn};

#[derive(SystemParam)]
pub(crate) struct MediaFeaturesParam<'w, 's> {
    flags_query: Query<'w, 's, &'static StyleFlags>,
    cameras_query: Query<'w, 's, &'static RenderTarget>,
    window_media_features_query: Query<'w, 's, &'static WindowMediaFeatures>,
    primary_window: Option<Single<'w, 's, Entity, With<PrimaryWindow>>>,
}

impl<'w, 's> MediaFeaturesParam<'w, 's> {
    pub fn get_window_media_features(&self, camera: Entity) -> Option<&WindowMediaFeatures> {
        let primary_window = self.primary_window.as_deref().copied();
        let render_target = self.cameras_query.get(camera).ok()?;
        if let Some(NormalizedRenderTarget::Window(window)) =
            render_target.normalize(primary_window)
        {
            self.window_media_features_query.get(window.entity()).ok()
        } else {
            None
        }
    }

    fn get_media_features_provider<'a>(
        &'a self,
        entity: Entity,
        computed_ui_target_camera: Option<&'a ComputedUiTargetCamera>,
        computed_ui_render_target_info: Option<&'a ComputedUiRenderTargetInfo>,
    ) -> MediaFeaturesProviderImpl<'a, 'w, 's> {
        MediaFeaturesProviderImpl {
            entity,
            computed_ui_target_camera,
            computed_ui_render_target_info,
            params: self,
        }
    }
}

struct MediaFeaturesProviderImpl<'a, 'w, 's> {
    entity: Entity,
    computed_ui_target_camera: Option<&'a ComputedUiTargetCamera>,
    computed_ui_render_target_info: Option<&'a ComputedUiRenderTargetInfo>,
    params: &'a MediaFeaturesParam<'w, 's>,
}

impl MediaFeaturesProviderImpl<'_, '_, '_> {
    fn set_flags(&self, depends_on_media_flags: DependsOnMediaFeaturesFlags) {
        if let Ok(flags) = self.params.flags_query.get(self.entity) {
            flags.depends_on_media_flags.insert(depends_on_media_flags);
        }
    }
}

impl MediaFeaturesProvider for MediaFeaturesProviderImpl<'_, '_, '_> {
    fn get_color_scheme(&self) -> Option<ColorScheme> {
        self.set_flags(DependsOnMediaFeaturesFlags::DEPENDS_ON_WINDOW);
        self.params
            .get_window_media_features(self.computed_ui_target_camera?.get()?)?
            .color_scheme
    }

    fn get_resolution(&self) -> Option<f32> {
        self.set_flags(DependsOnMediaFeaturesFlags::DEPENDS_ON_COMPUTE_TARGET_INFO);
        Some(self.computed_ui_render_target_info?.scale_factor())
    }

    fn get_viewport_width(&self) -> Option<u32> {
        self.set_flags(DependsOnMediaFeaturesFlags::DEPENDS_ON_COMPUTE_TARGET_INFO);
        Some(
            self.computed_ui_render_target_info?
                .logical_size()
                .as_uvec2()
                .x,
        )
    }

    fn get_viewport_height(&self) -> Option<u32> {
        self.set_flags(DependsOnMediaFeaturesFlags::DEPENDS_ON_COMPUTE_TARGET_INFO);
        Some(
            self.computed_ui_render_target_info?
                .logical_size()
                .as_uvec2()
                .y,
        )
    }

    fn get_aspect_ratio(&self) -> Option<f32> {
        self.set_flags(DependsOnMediaFeaturesFlags::DEPENDS_ON_COMPUTE_TARGET_INFO);
        let viewport_size = self.computed_ui_render_target_info?.logical_size();
        Some(viewport_size.x / viewport_size.y)
    }
}

/// One DFS step in [`calculate_styles_and_set_vars`]
enum TraversalOp {
    /// Entity on the marked ancestor spine of an entity that needs its style recalculated.
    /// Its style is recalculated if needed, its [`NearestVarAncestor`] is refreshed, and if
    /// vars changed (here or above), its descendants are marked to resolve property values.
    Enter {
        entity: Entity,
        /// Parent this entity was reached from. `None` only for roots.
        parent: Option<Entity>,
        nearest_var_ancestor: Option<Entity>,
        ancestor_vars_changed: bool,
    },
    /// Entity outside the marked spine below an entity whose vars changed.
    /// Only its [`NearestVarAncestor`] is refreshed and it gets marked to resolve property values.
    Propagate {
        entity: Entity,
        /// Parent this entity was reached from.
        parent: Entity,
        nearest_var_ancestor: Option<Entity>,
    },
    /// Removes `hash_stack[start..]` from the ancestor bloom filter.
    Leave { start: usize },
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct StyledEntityData {
    name_or_entity: NameOrEntity,
    effective_style_sheet: &'static EffectiveStyleSheet,
    maybe_inline_style: Option<&'static RawInlineStyle>,
    active_blocks: &'static mut StyleActiveBlocks,
    marker: &'static mut StyleMarkers,
    // TextSpan does not have ComputedUiTargetCamera or ComputedUiRenderTargetInfo
    maybe_computed_ui_target_camera: Option<&'static ComputedUiTargetCamera>,
    maybe_computed_ui_render_target_info: Option<&'static ComputedUiRenderTargetInfo>,
    vars: &'static mut StyleVars,
    nearest_var_ancestor: &'static mut NearestVarAncestor,
}

#[derive(SystemParam)]
pub(crate) struct ParallelDfsParam<'w, 's> {
    asset_server: Res<'w, AssetServer>,
    style_sheets: Res<'w, Assets<StyleSheet>>,
    style_blocks: Res<'w, Assets<StyleBlock>>,
    media_features_param: MediaFeaturesParam<'w, 's>,
    element_ref_system_param: css_selector::ElementRefSystemParam<'w, 's>,
    styled_children: StyledChildren<'w, 's>,
}

/// Calculates styles and vars of entities that need it, in a single parent-before-child
/// traversal that also:
/// - maintains each visited entity's [`NearestVarAncestor`] skip-list pointer, and
/// - marks every descendant of an entity whose vars changed to resolve its property values.
///
/// Only the ancestor spines of dirty entities, plus subtrees below var-changed entities, are visited.
pub(crate) fn calculate_styles_and_set_vars(
    styled_entities_query: Query<StyledEntityData>,
    parallel: ParallelDfsParam,
) {
    // Pass 1: find entities that need recalculation.
    let dirty_entities: EntityHashSet = styled_entities_query
        .iter()
        .filter_map(|entity_data| {
            entity_data
                .marker
                .needs_calculate_style()
                .then_some(entity_data.name_or_entity.entity)
        })
        .collect();

    if dirty_entities.is_empty() {
        return;
    }

    // Pass 2: mark each dirty entity's ancestor spine up to the root.
    let (marked, leaves, roots) = parallel
        .styled_children
        .mark_ancestor_spine(dirty_entities.iter().copied());

    // Pass 3: DFS from the roots, maintaining a shared ancestor `BloomFilter` via push/pop.
    // Non-recursive to avoid stack overflow on deep UI.

    // Large enough subtrees are split off into their own `ComputeTaskPool` tasks.
    // We need to calculate subtree sizes if there are enough dirty_entities for parallelization
    let sizes: Option<EntityHashMap<usize>> =
        (dirty_entities.len() > 4 * MIN_BATCH_SIZE).then(|| {
            parallel
                .styled_children
                .compute_marked_subtree_sizes(&marked, &dirty_entities, &roots)
        });

    #[cfg(feature = "trace")]
    tracing::info!(
        dirty_len = dirty_entities.len(),
        marked_len = marked.len(),
        sizes_calculated = sizes.is_some(),
        "calculate_styles_and_set_vars size calculation",
    );

    let ctx = Ctx {
        parallel: &parallel,
        marked: &marked,
        leaves: &leaves,
        sizes: sizes.as_ref(),
        styled_entities_query: &styled_entities_query,
    };

    let root_op = |entity| TraversalOp::Enter {
        entity,
        parent: None,
        nearest_var_ancestor: None,
        ancestor_vars_changed: false,
    };

    if ctx.sizes.is_some() {
        ComputeTaskPool::get().scope(|scope| {
            let scope: &Scope<_> = scope;

            // Group small UI trees together, so each task has enough work.
            let mut remaining_size = dirty_entities.len();
            let mut batch = Vec::new();
            let mut batch_size = 0;
            for root in roots {
                batch.push(root_op(root));
                batch_size += parallel_dfs::child_size(ctx.sizes, root);
                if parallel_dfs::should_fork(batch_size, remaining_size) {
                    let stack = std::mem::take(&mut batch);
                    scope.spawn(async move {
                        process_chunk(
                            stack,
                            selectors::bloom::BloomFilter::new(),
                            batch_size,
                            ctx,
                            Some(scope),
                        );
                    });
                    remaining_size = remaining_size.saturating_sub(batch_size);
                    batch_size = 0;
                }
            }

            // The rest runs on this thread instead of in a new task. Spawned tasks
            // (including the ones forked from here) are awaited when the scope ends.
            process_chunk(
                batch,
                selectors::bloom::BloomFilter::new(),
                remaining_size,
                ctx,
                Some(scope),
            );
        });
    } else {
        process_chunk(
            roots.into_iter().map(root_op).collect(),
            selectors::bloom::BloomFilter::new(),
            dirty_entities.len(),
            ctx,
            None,
        );
    }
}

#[derive(Copy, Clone)]
struct Ctx<'env, 'w, 's, 'qw, 'qs> {
    parallel: &'env ParallelDfsParam<'w, 's>,
    marked: &'env EntityHashSet,
    leaves: &'env EntityHashSet,
    sizes: Option<&'env EntityHashMap<usize>>,
    styled_entities_query: &'env Query<'qw, 'qs, StyledEntityData>,
}

impl Ctx<'_, '_, '_, '_, '_> {
    /// Checks, from the child's side, that `entity` was reached from its real parent.
    ///
    /// Tasks get disjoint subtrees only if every entity is reachable from a single parent.
    /// `Children` and `ChildOf` can disagree, so a stale `Children` entry is reported and
    /// its subtree is skipped instead of being processed twice (possibly concurrently).
    fn reached_from_parent(&self, entity: Entity, parent: Entity) -> bool {
        let actual_parent = self.parallel.styled_children.get_parent(entity);
        if actual_parent == Some(parent) {
            return true;
        }
        bevy_utils::once!(error!(
            "Entity {entity} is listed in the Children of {parent}, but its ChildOf points to \
             {actual_parent:?}. Skipping style calculation for its subtree."
        ));
        false
    }
}

fn process_chunk<'env, 'scope>(
    mut stack: Vec<TraversalOp>,
    mut filter: selectors::bloom::BloomFilter,
    mut remaining_size: usize,
    ctx: Ctx<'env, '_, '_, '_, '_>,
    scope: Option<&'scope Scope<'scope, 'env, ()>>,
) {
    #[cfg(feature = "trace")]
    let _guard = tracing::info_span!("calculate_styles_and_set_vars::process_chunk").entered();
    #[cfg(feature = "trace")]
    tracing::info!(
        stack_len = stack.len(),
        remaining_size,
        parallel = scope.is_some(),
        "calculate_styles_and_set_vars::process_chunk",
    );

    // Ancestor hashes added to `filter` by this chunk. Ancestors processed by a parent
    // chunk are already in the cloned filter and are never removed here.
    let mut hash_stack: Vec<u32> = Vec::new();

    while let Some(op) = stack.pop() {
        match op {
            TraversalOp::Leave { start } => {
                for &hash in &hash_stack[start..] {
                    filter.remove_hash(hash);
                }
                hash_stack.truncate(start);
            }
            TraversalOp::Propagate {
                entity,
                parent,
                nearest_var_ancestor,
            } => {
                if !ctx.reached_from_parent(entity, parent) {
                    continue;
                }

                let mut nearest_for_children = nearest_var_ancestor;
                // SAFETY: Ancestor nodes are already processed and this subtree is
                // only processed here, so no aliasing can happen
                if let Ok(mut entity_data) =
                    unsafe { ctx.styled_entities_query.get_unchecked(entity) }
                {
                    entity_data.marker.set_needs_resolve_property_values();
                    entity_data
                        .nearest_var_ancestor
                        .set_if_neq(NearestVarAncestor(nearest_var_ancestor));
                    if !entity_data.vars.is_empty() {
                        nearest_for_children = Some(entity);
                    }
                }

                // Entities outside the marked spine have no marked descendants,
                // so the whole subtree is propagated.
                stack.extend(
                    ctx.parallel
                        .styled_children
                        .iter_children(entity)
                        .map(|child| TraversalOp::Propagate {
                            entity: child,
                            parent: entity,
                            nearest_var_ancestor: nearest_for_children,
                        }),
                );
            }
            TraversalOp::Enter {
                entity,
                parent,
                nearest_var_ancestor,
                ancestor_vars_changed,
            } => {
                if let Some(parent) = parent
                    && !ctx.reached_from_parent(entity, parent)
                {
                    continue;
                }

                let maybe_element_ref =
                    css_selector::ElementRef::get(entity, &ctx.parallel.element_ref_system_param);

                let mut vars_changed = ancestor_vars_changed;
                let mut nearest_for_children = nearest_var_ancestor;

                // SAFETY: Ancestor nodes are already processed and this subtree is
                // only processed here, so no aliasing can happen
                if let Ok(mut entity_data) =
                    unsafe { ctx.styled_entities_query.get_unchecked(entity) }
                {
                    entity_data
                        .nearest_var_ancestor
                        .set_if_neq(NearestVarAncestor(nearest_var_ancestor));

                    if entity_data.marker.needs_calculate_style() {
                        remaining_size = remaining_size.saturating_sub(1);
                        if let Some(element_ref) = &maybe_element_ref {
                            vars_changed |= recalculate_one(
                                &ctx.parallel.asset_server,
                                &ctx.parallel.style_sheets,
                                &ctx.parallel.style_blocks,
                                &ctx.parallel.media_features_param,
                                element_ref,
                                &filter,
                                &mut entity_data,
                            );
                        }
                    }

                    if ancestor_vars_changed {
                        // No-op if style still needs to be calculated
                        entity_data.marker.set_needs_resolve_property_values();
                    }

                    if !entity_data.vars.is_empty() {
                        nearest_for_children = Some(entity);
                    }
                }

                let is_leaf = ctx.leaves.contains(&entity);
                if is_leaf && !vars_changed {
                    // Nothing below can change
                    continue;
                }

                if let Some(element_ref) = &maybe_element_ref {
                    let start = hash_stack.len();
                    hash_stack.extend(style_data_unique_hashes(element_ref.borrow()));
                    if hash_stack.len() > start {
                        for &hash in &hash_stack[start..] {
                            filter.insert_hash(hash);
                        }
                        stack.push(TraversalOp::Leave { start });
                    }
                }

                let fork_scope = scope.filter(|_| remaining_size > 2 * MIN_BATCH_SIZE);
                let prefix_start = stack.len();
                let mut prefix_size = 0;

                for child in ctx.parallel.styled_children.iter_children(entity) {
                    if !is_leaf && ctx.marked.contains(&child) {
                        stack.push(TraversalOp::Enter {
                            entity: child,
                            parent: Some(entity),
                            nearest_var_ancestor: nearest_for_children,
                            ancestor_vars_changed: vars_changed,
                        });

                        let Some(scope) = fork_scope else {
                            continue;
                        };
                        prefix_size += parallel_dfs::child_size(ctx.sizes, child);
                        if parallel_dfs::should_fork(prefix_size, remaining_size) {
                            let sub_stack = stack.split_off(prefix_start);
                            remaining_size = remaining_size.saturating_sub(prefix_size);
                            let child_filter = filter.clone();
                            scope.spawn(async move {
                                process_chunk(
                                    sub_stack,
                                    child_filter,
                                    prefix_size,
                                    ctx,
                                    Some(scope),
                                );
                            });
                            prefix_size = 0;
                        }
                    } else if vars_changed {
                        stack.push(TraversalOp::Propagate {
                            entity: child,
                            parent: entity,
                            nearest_var_ancestor: nearest_for_children,
                        });
                    }
                }
            }
        }
    }
}

/// Recalculates the style of a single entity.
/// Returns `true` if the vars of the entity changed.
fn recalculate_one(
    asset_server: &AssetServer,
    style_sheets: &Assets<StyleSheet>,
    style_blocks: &Assets<StyleBlock>,
    media_features_param: &MediaFeaturesParam,
    element_ref: &css_selector::ElementRef,
    ancestor_filter: &selectors::bloom::BloomFilter,
    entity_data: &mut StyledEntityDataItem<'_, '_>,
) -> bool {
    let entity = entity_data.name_or_entity.entity;
    let name_or_entity = &entity_data.name_or_entity;

    let EffectiveStyleSheet::Handle(style_sheet_id) = entity_data.effective_style_sheet else {
        // No style sheet, so no vars.
        return StyleVars::replace_vars(&mut entity_data.vars, std::iter::empty());
    };

    let Some(style_sheet) = style_sheets.get(style_sheet_id) else {
        // StyleSheet is not loaded yet
        return false;
    };

    if asset_server.is_managed(style_sheet_id) && !asset_server.is_loaded(style_sheet_id) {
        warn!(
            "Stylesheet '{path:?}' not loaded yet: {load_states:?}",
            path = asset_server.get_path(style_sheet_id),
            load_states = asset_server.get_load_states(style_sheet_id)
        );
        return false;
    }
    if let Some(inline_style) = entity_data.maybe_inline_style
        && !inline_style.is_loaded(asset_server)
    {
        warn!(
            "InlineStyle on '{name_or_entity}' not loaded yet: {load_states:?}",
            load_states = asset_server.get_load_states(inline_style)
        );
        return false;
    }
    debug!("Calculating style on '{name_or_entity}'");
    entity_data.marker.finish_calculate_style();

    let media_provider = media_features_param.get_media_features_provider(
        entity,
        entity_data.maybe_computed_ui_target_camera,
        entity_data.maybe_computed_ui_render_target_info,
    );
    let mut new_blocks = style_sheet.get_matching_block_ids_for_element(
        element_ref,
        &media_provider,
        Some(ancestor_filter),
    );

    if let Some(inline_style) = entity_data.maybe_inline_style {
        new_blocks.push(inline_style.style_block_id());
    }

    if entity_data.active_blocks.active_blocks != new_blocks {
        trace!("Active blocks on '{name_or_entity}': {new_blocks:?}");
        entity_data.active_blocks.active_blocks = new_blocks;
    }

    let style_resolver = StyleResolver::new(style_blocks, &*entity_data.active_blocks);

    let new_vars = style_resolver.resolve_vars();

    let vars_changed = StyleVars::replace_vars(&mut entity_data.vars, new_vars);
    if vars_changed {
        trace!(
            "Setting vars on '{name_or_entity}': {:?}",
            &**entity_data.vars
        );
    }
    vars_changed
}
