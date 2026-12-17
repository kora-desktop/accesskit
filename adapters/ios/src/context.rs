// Copyright 2026 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{ActionHandler, ActionRequest};
use accesskit_consumer::{FilterCache, FilterResult, FullNodeId, NodeRef, Tree};
use block2::RcBlock;
use hashbrown::HashMap;
use objc2::rc::{Retained, WeakId};
use objc2_foundation::MainThreadMarker;
use objc2_foundation::{NSArray, NSObject, NSRunLoop, NSRunLoopCommonModes, NSTimer};
use objc2_ui_kit::UIView;
use std::fmt::Debug;
use std::ptr::NonNull;
use std::time::{Duration, Instant};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::event::{LayoutPacing, LayoutPost, post_layout_changed};
use crate::filters::filter_for_is_accessibility_element_with;
use crate::node::PlatformNode;

pub(crate) trait ActionHandlerNoMut {
    fn do_action(&self, request: ActionRequest);
}

pub(crate) struct ActionHandlerWrapper<H: ActionHandler>(RefCell<H>);

impl<H: 'static + ActionHandler> ActionHandlerWrapper<H> {
    pub(crate) fn new(inner: H) -> Self {
        Self(RefCell::new(inner))
    }
}

impl<H: ActionHandler> ActionHandlerNoMut for ActionHandlerWrapper<H> {
    fn do_action(&self, request: ActionRequest) {
        self.0.borrow_mut().do_action(request)
    }
}

pub(crate) struct Context {
    pub(crate) view: WeakId<UIView>,
    pub(crate) tree: RefCell<Tree>,
    pub(crate) action_handler: Rc<dyn ActionHandlerNoMut>,
    platform_nodes: RefCell<HashMap<FullNodeId, Retained<PlatformNode>>>,
    /// Each container's elements, until the tree changes. UIKit reads a
    /// container by index and asks for the whole list again for every index.
    elements: RefCell<HashMap<FullNodeId, Retained<NSArray<NSObject>>>>,
    /// What the filter said of each node, and whether each is an element,
    /// until the tree changes. One read of the tree asks this of every node
    /// several times, and each answer judged all the node's ancestors again.
    filter_results: RefCell<FilterCache>,
    element_results: RefCell<HashMap<FullNodeId, FilterResult>>,
    pub(crate) platform_focus: RefCell<Option<FullNodeId>>,
    /// The scroll view VoiceOver last scrolled, until its new position is
    /// told.
    pub(crate) scrolled: Cell<Option<FullNodeId>>,
    layout_pacing: RefCell<LayoutPacing>,
    pub(crate) mtm: MainThreadMarker,
}

impl Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("view", &self.view)
            .field("tree", &self.tree)
            .field("action_handler", &"ActionHandler")
            .field("platform_nodes", &self.platform_nodes)
            .field("platform_focus", &self.platform_focus)
            .field("mtm", &self.mtm)
            .finish()
    }
}

impl Context {
    pub(crate) fn new(
        view: WeakId<UIView>,
        tree: Tree,
        action_handler: Rc<dyn ActionHandlerNoMut>,
        mtm: MainThreadMarker,
    ) -> Rc<Self> {
        Rc::new(Self {
            view,
            tree: RefCell::new(tree),
            action_handler,
            platform_nodes: RefCell::new(HashMap::new()),
            elements: RefCell::new(HashMap::new()),
            filter_results: RefCell::default(),
            element_results: RefCell::new(HashMap::new()),
            platform_focus: RefCell::new(None),
            scrolled: Cell::new(None),
            layout_pacing: RefCell::new(LayoutPacing::default()),
            mtm,
        })
    }

    /// Tells assistive technology that the layout changed, when
    /// [`LayoutPacing`] lets it. Each notice makes VoiceOver read the views
    /// again on the main thread, where the app also draws.
    pub(crate) fn layout_changed(self: &Rc<Self>) {
        let post = self.layout_pacing.borrow_mut().request(Instant::now());
        match post {
            LayoutPost::Now => post_layout_changed(),
            LayoutPost::After(delay) => self.layout_changed_after(delay),
            LayoutPost::Waiting => {}
        }
    }

    fn layout_changed_after(self: &Rc<Self>, delay: Duration) {
        let context = Rc::downgrade(self);
        run_after(delay, move || {
            let Some(context) = context.upgrade() else {
                return;
            };
            let left = context
                .layout_pacing
                .borrow_mut()
                .timer_fired(Instant::now());
            match left {
                Some(left) => context.layout_changed_after(left),
                None => post_layout_changed(),
            }
        });
    }

    pub(crate) fn something_scrolled(&self) {
        self.layout_pacing.borrow_mut().scrolled(Instant::now());
    }

    pub(crate) fn get_or_create_platform_node(
        self: &Rc<Self>,
        id: FullNodeId,
    ) -> Option<Retained<PlatformNode>> {
        if let Some(result) = self.platform_nodes.borrow().get(&id) {
            return Some(result.clone());
        }

        let result = PlatformNode::new(self, id)?;
        self.platform_nodes.borrow_mut().insert(id, result.clone());
        Some(result)
    }

    /// The elements of the node `id`, made by `make` once per tree state.
    pub(crate) fn elements(
        &self,
        id: FullNodeId,
        make: impl FnOnce() -> Retained<NSArray<NSObject>>,
    ) -> Retained<NSArray<NSObject>> {
        if let Some(elements) = self.elements.borrow().get(&id) {
            return elements.clone();
        }
        let elements = make();
        self.elements.borrow_mut().insert(id, elements.clone());
        elements
    }

    /// [`filter`](crate::filters::filter) of `node`, in the current tree.
    pub(crate) fn filter(&self, node: &NodeRef) -> FilterResult {
        self.filter_results.borrow_mut().common_filter(node)
    }

    /// [`filter_for_is_accessibility_element`] of `node`, in the current tree.
    pub(crate) fn is_element(&self, node: &NodeRef) -> FilterResult {
        if let Some(result) = self.element_results.borrow().get(&node.id()) {
            return *result;
        }
        let result =
            filter_for_is_accessibility_element_with(node, &|node: &NodeRef| self.filter(node));
        self.element_results.borrow_mut().insert(node.id(), result);
        result
    }

    pub(crate) fn tree_changed(&self) {
        self.elements.borrow_mut().clear();
        *self.filter_results.borrow_mut() = FilterCache::new();
        self.element_results.borrow_mut().clear();
    }

    pub(crate) fn remove_platform_node(&self, id: FullNodeId) -> Option<Retained<PlatformNode>> {
        let mut platform_nodes = self.platform_nodes.borrow_mut();
        platform_nodes.remove(&id)
    }

    pub(crate) fn do_action(&self, request: ActionRequest) {
        self.action_handler.do_action(request);
    }
}

/// Runs `f` on the main run loop after `delay`.
fn run_after(delay: Duration, f: impl Fn() + 'static) {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| f());
    unsafe {
        let timer =
            NSTimer::timerWithTimeInterval_repeats_block(delay.as_secs_f64(), false, &block);
        // Common modes, so the notice is not held while UIKit tracks a touch.
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
}
