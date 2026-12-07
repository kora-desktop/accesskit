// Copyright 2026 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{ActionHandler, ActionRequest};
use accesskit_consumer::{FullNodeId, Tree};
use block2::RcBlock;
use hashbrown::HashMap;
use objc2::rc::{Retained, WeakId};
use objc2_foundation::MainThreadMarker;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
use objc2_ui_kit::UIView;
use std::fmt::Debug;
use std::ptr::NonNull;
use std::time::{Duration, Instant};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::event::{LayoutPacing, LayoutPost, post_layout_changed};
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
            platform_focus: RefCell::new(None),
            scrolled: Cell::new(None),
            layout_pacing: RefCell::new(LayoutPacing::default()),
            mtm,
        })
    }

    /// Tells assistive technology that the layout changed, at most once per
    /// [`crate::event::LAYOUT_INTERVAL`]; a change inside an interval is told
    /// when it ends. Each notice makes VoiceOver read the views again on the
    /// main thread, where the app also draws.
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
            if let Some(context) = context.upgrade() {
                context.layout_pacing.borrow_mut().posted(Instant::now());
                post_layout_changed();
            }
        });
    }

    /// Tells assistive technology that the layout changed once it has been
    /// still for [`crate::event::SETTLE_DELAY`], as rows scroll in and out.
    pub(crate) fn layout_settled(self: &Rc<Self>) {
        let delay = self.layout_pacing.borrow_mut().settle(Instant::now());
        if let Some(delay) = delay {
            self.settle_after(delay);
        }
    }

    fn settle_after(self: &Rc<Self>, delay: Duration) {
        let context = Rc::downgrade(self);
        run_after(delay, move || {
            let Some(context) = context.upgrade() else {
                return;
            };
            let left = context
                .layout_pacing
                .borrow_mut()
                .settle_fired(Instant::now());
            match left {
                Some(left) => context.settle_after(left),
                None => post_layout_changed(),
            }
        });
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
