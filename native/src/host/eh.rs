//! Port of game.js invoke_* and _emscripten_throw_longjmp.
use crate::engine::Host;
use anyhow::{Context, Result};
use wasmtime::{Caller, Val};
#[derive(Debug)]
pub struct EmscriptenEh;
impl std::fmt::Display for EmscriptenEh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EmscriptenSjLj")
    }
}
impl std::error::Error for EmscriptenEh {}
#[derive(Debug)]
pub struct Exit(pub i32);
impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit({})", self.0)
    }
}
impl std::error::Error for Exit {}
#[derive(Debug)]
pub struct Unwind;
impl std::fmt::Display for Unwind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unwind")
    }
}
impl std::error::Error for Unwind {}
pub fn call(c: &mut Caller<'_, Host>, name: &str, args: &[Val]) -> Result<Vec<Val>> {
    let f = c
        .get_export(name)
        .and_then(|e| e.into_func())
        .with_context(|| format!("missing export {name}"))?;
    let mut out = f
        .ty(&*c)
        .results()
        .map(|t| Val::default_for_ty(&t).unwrap())
        .collect::<Vec<_>>();
    f.call(c, args, &mut out)?;
    Ok(out)
}
pub fn invoke(c: &mut Caller<'_, Host>, args: &[Val], out: &mut [Val]) -> Result<()> {
    let sp = call(c, "emscripten_stack_get_current", &[])?;
    let t = c
        .get_export("__indirect_function_table")
        .and_then(|e| e.into_table())
        .context("missing function table")?;
    let index = args[0].i64().context("invoke index must be i64")? as u64;
    let f = t
        .get(&mut *c, index)
        .and_then(|r| match r {
            wasmtime::Ref::Func(f) => f,
            _ => None,
        })
        .context("null invoke table entry")?;
    if let Err(e) = f.call(&mut *c, &args[1..], out) {
        // The JS catch restores the stack BEFORE testing instanceof EmscriptenEH.
        call(c, "_emscripten_stack_restore", &sp)?;
        if e.downcast_ref::<EmscriptenEh>().is_none() {
            return Err(e.into());
        }
        call(c, "setThrew", &[Val::I64(1), Val::I32(0)])?;
        // JS undefined coerces to 0 for i32; j-returning wrappers explicitly return 0n.
        for v in out {
            *v = match v {
                Val::I64(_) => Val::I64(0),
                Val::I32(_) => Val::I32(0),
                _ => anyhow::bail!("unexpected invoke result"),
            };
        }
    }
    Ok(())
}
