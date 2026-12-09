use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::Arc,
};

use crate::error::ApplicationError;

/// A state-changing request.
pub trait Command: Send + 'static {
    type Output;
}

/// Handles exactly one command type.
pub trait CommandHandler<C: Command>: Send + Sync {
    fn handle(&self, command: C) -> Result<C::Output, ApplicationError>;
}

/// A read-only request.
pub trait Query: Send + 'static {
    type Output;
}

/// Handles exactly one query type.
pub trait QueryHandler<Q: Query>: Send + Sync {
    fn handle(&self, query: Q) -> Result<Q::Output, ApplicationError>;
}

type BoxedCommandHandler<C> =
    Box<dyn Fn(C) -> Result<<C as Command>::Output, ApplicationError> + Send + Sync>;
type BoxedQueryHandler<Q> =
    Box<dyn Fn(Q) -> Result<<Q as Query>::Output, ApplicationError> + Send + Sync>;

/// Type-erased command dispatcher. Handlers are registered once at startup.
#[derive(Default)]
pub struct CommandBus {
    handlers: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl CommandBus {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<C, H>(&mut self, handler: H)
    where
        C: Command,
        H: CommandHandler<C> + 'static,
    {
        let handler: Arc<H> = Arc::new(handler);
        let boxed: BoxedCommandHandler<C> = Box::new(move |command| handler.handle(command));
        self.handlers.insert(TypeId::of::<C>(), Box::new(boxed));
    }

    pub fn dispatch<C: Command>(&self, command: C) -> Result<C::Output, ApplicationError> {
        let entry = self.handlers.get(&TypeId::of::<C>()).ok_or_else(|| {
            ApplicationError::HandlerNotRegistered(std::any::type_name::<C>().to_owned())
        })?;
        let handler = entry.downcast_ref::<BoxedCommandHandler<C>>().ok_or_else(|| {
            ApplicationError::HandlerNotRegistered(std::any::type_name::<C>().to_owned())
        })?;
        handler(command)
    }

    #[must_use]
    pub fn has_handler<C: Command>(&self) -> bool {
        self.handlers.contains_key(&TypeId::of::<C>())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }
}

/// Type-erased query dispatcher.
#[derive(Default)]
pub struct QueryBus {
    handlers: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl QueryBus {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<Q, H>(&mut self, handler: H)
    where
        Q: Query,
        H: QueryHandler<Q> + 'static,
    {
        let handler: Arc<H> = Arc::new(handler);
        let boxed: BoxedQueryHandler<Q> = Box::new(move |query| handler.handle(query));
        self.handlers.insert(TypeId::of::<Q>(), Box::new(boxed));
    }

    pub fn dispatch<Q: Query>(&self, query: Q) -> Result<Q::Output, ApplicationError> {
        let entry = self.handlers.get(&TypeId::of::<Q>()).ok_or_else(|| {
            ApplicationError::HandlerNotRegistered(std::any::type_name::<Q>().to_owned())
        })?;
        let handler = entry.downcast_ref::<BoxedQueryHandler<Q>>().ok_or_else(|| {
            ApplicationError::HandlerNotRegistered(std::any::type_name::<Q>().to_owned())
        })?;
        handler(query)
    }

    #[must_use]
    pub fn has_handler<Q: Query>(&self) -> bool {
        self.handlers.contains_key(&TypeId::of::<Q>())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }
}
