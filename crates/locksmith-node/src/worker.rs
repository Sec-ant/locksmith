//! Run in-memory operations on the Node worker pool and settle their promises.

use napi::{
    Env, Task,
    bindgen_prelude::{AsyncTask, ToNapiValue, TypeName},
};

use crate::diagnostic::{self, Result};

type Work<T> = Box<dyn FnOnce() -> Result<T> + Send>;

/// Work run on a Node worker thread. Resolution errors reject the JavaScript promise.
pub struct Job<T>(Option<Work<T>>);

impl<T: Send + ToNapiValue + TypeName + 'static> Task for Job<T> {
    type Output = Result<T>;
    type JsValue = T;

    fn compute(&mut self) -> napi::Result<Self::Output> {
        Ok(self.0.take().expect("a Node task runs once")())
    }
    fn resolve(&mut self, env: Env, output: Result<T>) -> napi::Result<T> {
        match output {
            Ok(value) => Ok(value),
            Err(error) => Err(diagnostic::exception(&env, error)?),
        }
    }
}

pub(super) fn job<T: Send + ToNapiValue + TypeName + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> AsyncTask<Job<T>> {
    AsyncTask::new(Job(Some(Box::new(work))))
}
