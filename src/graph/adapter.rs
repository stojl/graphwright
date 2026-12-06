use super::{Computed, Operation, OperationFailure, Slot};
use crate::{
    Node, Param, Result, Value, query,
    value::{Erased, downcast},
};
use std::{any::type_name, fmt, sync::Arc};

/// An ordered projection over selected handles.
pub struct Projection<T>(Vec<(String, Node<T>)>);
pub struct KeyedProjection<T>(Projection<T>);

impl<T: Value> Projection<T> {
    pub fn new(members: impl IntoIterator<Item = (String, Node<T>)>) -> Self {
        Self(members.into_iter().collect())
    }

    pub fn keyed(self) -> KeyedProjection<T> {
        KeyedProjection(self)
    }

    /// Visit the projected handles in collection order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, Node<T>)> + DoubleEndedIterator {
        self.0.iter().map(|(key, node)| (key.as_str(), *node))
    }
}

pub enum Shape {
    Scalar,
    Ordered(Vec<String>),
    Keyed(Vec<String>),
}

pub struct Slots {
    pub(super) shape: Shape,
    pub(super) slots: Vec<Slot>,
}

/// A typed argument accepted by the graph builder. Implemented for scalar handles
/// and collection projections.
pub trait Dependency: sealed::Dependency + Send + Sync + 'static {
    type Stored<'a>;
    type Borrowed<'a>;
    #[doc(hidden)]
    fn slots(&self) -> Slots;
    #[doc(hidden)]
    fn read<'a>(
        &'a self,
        values: &mut std::slice::Iter<'_, &'a Erased>,
    ) -> Result<Self::Stored<'a>>;
    #[doc(hidden)]
    fn pass<'a>(stored: &'a Self::Stored<'_>) -> Self::Borrowed<'a>;
}

fn next<'a, T: Value>(values: &mut std::slice::Iter<'_, &'a Erased>) -> Result<&'a T> {
    downcast(
        values
            .next()
            .ok_or_else(|| query("missing execution dependency"))?,
    )
}

impl<T: Value> Dependency for Node<T> {
    type Stored<'a> = &'a T;
    type Borrowed<'a> = &'a T;
    fn slots(&self) -> Slots {
        Slots {
            shape: Shape::Scalar,
            slots: vec![self.raw],
        }
    }
    fn read<'a>(&self, values: &mut std::slice::Iter<'_, &'a Erased>) -> Result<&'a T> {
        next(values)
    }
    fn pass<'a>(stored: &'a Self::Stored<'_>) -> Self::Borrowed<'a> {
        stored
    }
}

impl<T: Value> Dependency for Param<T> {
    type Stored<'a> = &'a T;
    type Borrowed<'a> = &'a T;
    fn slots(&self) -> Slots {
        self.node().slots()
    }
    fn read<'a>(&self, values: &mut std::slice::Iter<'_, &'a Erased>) -> Result<&'a T> {
        next(values)
    }
    fn pass<'a>(stored: &'a Self::Stored<'_>) -> Self::Borrowed<'a> {
        stored
    }
}

impl<T: Value> Dependency for Projection<T> {
    type Stored<'a> = Vec<&'a T>;
    type Borrowed<'a> = &'a [&'a T];
    fn slots(&self) -> Slots {
        Slots {
            shape: Shape::Ordered(self.0.iter().map(|(key, _)| key.clone()).collect()),
            slots: self.0.iter().map(|(_, node)| node.raw).collect(),
        }
    }
    fn read<'a>(&self, values: &mut std::slice::Iter<'_, &'a Erased>) -> Result<Vec<&'a T>> {
        self.0.iter().map(|_| next(values)).collect()
    }
    fn pass<'a>(stored: &'a Self::Stored<'_>) -> Self::Borrowed<'a> {
        stored
    }
}

impl<T: Value> Dependency for KeyedProjection<T> {
    type Stored<'a> = Vec<(&'a str, &'a T)>;
    type Borrowed<'a> = &'a [(&'a str, &'a T)];
    fn slots(&self) -> Slots {
        let (keys, slots) = self
            .0
            .0
            .iter()
            .map(|(key, node)| (key.clone(), node.raw))
            .unzip();
        Slots {
            shape: Shape::Keyed(keys),
            slots,
        }
    }
    fn read<'a>(
        &'a self,
        values: &mut std::slice::Iter<'_, &'a Erased>,
    ) -> Result<Self::Stored<'a>> {
        self.0
            .0
            .iter()
            .map(|(key, _)| Ok((key.as_str(), next(values)?)))
            .collect()
    }
    fn pass<'a>(stored: &'a Self::Stored<'_>) -> Self::Borrowed<'a> {
        stored
    }
}

/// Typed function argument lists. Use a tuple of scalar and projection arguments.
pub trait Arguments<F, O, E>: sealed::Arguments {
    #[doc(hidden)]
    fn slots(&self) -> Vec<Slots>;
    #[doc(hidden)]
    fn operation(
        self,
        function: F,
        convert: fn(E) -> std::result::Result<Computed<O>, OperationFailure>,
    ) -> Arc<Operation>;
}

impl sealed::Arguments for () {}

impl<F, O, E: 'static> Arguments<F, O, E> for ()
where
    O: Value,
    F: Fn() -> E + Send + Sync + 'static,
{
    fn slots(&self) -> Vec<Slots> {
        Vec::new()
    }
    fn operation(
        self,
        function: F,
        convert: fn(E) -> std::result::Result<Computed<O>, OperationFailure>,
    ) -> Arc<Operation> {
        Arc::new(move |_| convert(function()).map(Computed::erase))
    }
}

macro_rules! arguments {
    ($($(($ty:ident, $arg:ident, $index:tt)),+);+ $(;)?) => {$(
        impl<$($ty: Dependency),+> sealed::Arguments for ($($ty,)+) {}

        impl<F, O, E: 'static, $($ty),+> Arguments<F, O, E> for ($($ty,)+)
        where
            O: Value,
            $($ty: Dependency,)+
            F: for<'a> Fn($($ty::Borrowed<'a>),+) -> E + Send + Sync + 'static,
        {
            fn slots(&self) -> Vec<Slots> {
                vec![$(self.$index.slots()),+]
            }

            fn operation(self, function: F, convert: fn(E) -> std::result::Result<Computed<O>, OperationFailure>) -> Arc<Operation> {
                Arc::new(move |values| {
                    let mut values = values.iter();
                    $(let $arg = self.$index.read(&mut values).map_err(|error| error.to_string())?;)+
                    convert(function($($ty::pass(&$arg)),+)).map(Computed::erase)
                })
            }
        }
    )+};
}

arguments! {
    (A,a,0);
    (A,a,0),(B,b,1);
    (A,a,0),(B,b,1),(C,c,2);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5),(I,i,6);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5),(I,i,6),(J,j,7);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5),(I,i,6),(J,j,7),(K,k,8);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5),(I,i,6),(J,j,7),(K,k,8),(L,l,9);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5),(I,i,6),(J,j,7),(K,k,8),(L,l,9),(M,m,10);
    (A,a,0),(B,b,1),(C,c,2),(D,d,3),(G,g,4),(H,h,5),(I,i,6),(J,j,7),(K,k,8),(L,l,9),(M,m,10),(N,n,11);
}

pub(super) fn domain_error<E: Value + fmt::Display>(error: E) -> OperationFailure {
    OperationFailure {
        message: error.to_string(),
        sources: Vec::new(),
        diagnostic: Some(Arc::new(error)),
        rust_type: Some(type_name::<E>()),
    }
}

pub(super) fn foreign_error<E: std::error::Error + 'static>(error: E) -> OperationFailure {
    let mut causes: Vec<&dyn std::error::Error> = vec![&error];
    while let Some(cause) = causes.last().and_then(|current| current.source()) {
        if causes.iter().any(|prior| std::ptr::eq(*prior, cause)) {
            break;
        }
        causes.push(cause);
    }
    OperationFailure {
        message: error.to_string(),
        sources: causes[1..].iter().map(ToString::to_string).collect(),
        diagnostic: None,
        rust_type: Some(type_name::<E>()),
    }
}

mod sealed {
    pub trait Dependency {}
    pub trait Arguments {}
    impl<T> Dependency for super::Node<T> {}
    impl<T> Dependency for super::Param<T> {}
    impl<T> Dependency for super::Projection<T> {}
    impl<T> Dependency for super::KeyedProjection<T> {}
}
