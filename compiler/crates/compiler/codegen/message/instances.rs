//! Instances. A buffer cannot hold one, so each is sent as an `InstanceHandle` in a list
//! beside the buffer and takes no bits in the message. A reader resolves each handle with
//! `Get`; reading from a client, it first checks that it is a handle, and that the instance is
//! of the schema's class.

use super::read::Reader;
use super::write::Writer;
use crate::codegen::luau_types::instance_class;
use crate::codegen::pieces::Piece;
use crate::layout::{InstanceKind, NodeId, PathId, Tail};
use crate::luau::builtins::TYPEOF;
use crate::luau::{BinOp, Block, Name, Stmt, assign, increase, local, when};
use crate::schema::Side;

impl<'a> Writer<'_, '_, 'a> {
    /// Adds the instance at `path` to the list beside the buffer: its handle, made the first
    /// time it is sent, or the empty handle for nil.
    pub(super) fn write_instance(&self, path: PathId, kind: InstanceKind) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let value = match kind {
            InstanceKind::Instance { .. } => {
                let cached = ast.index(emitter.piece(Piece::Handles), emitter.read(path));
                ast.or(cached, emitter.call(Piece::NewHandle, [emitter.read(path)]))
            }
            InstanceKind::Handle => ast.or(emitter.read(path), emitter.piece(Piece::EmptyHandle)),
        };
        vec![
            increase(ast.fixed("InstanceCount"), ast.number(1)),
            assign(ast.index(ast.fixed("Instances"), ast.fixed("InstanceCount")), value),
        ]
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Whether a node is only an instance, so a list of them skips those that did not arrive.
    pub(super) fn is_bare_instance(&self, node: NodeId) -> bool {
        let layout = self.emitter.layout;
        layout.leaves(node).is_empty() && matches!(layout.tails(node), [Tail::Instance { .. }])
    }

    /// Takes the next instance into the local `value`; nil if it did not arrive.
    pub(super) fn read_instance(&self, kind: InstanceKind<'a>, value: Name<'a>, out: &mut Block<'a>) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let received = emitter.temp('S');
        let from_client = self.from == Side::Client;
        out.push(increase(ast.fixed("InstanceCursor"), ast.number(1)));
        out.push(local(received, ast.index(ast.fixed("Instances"), ast.fixed("InstanceCursor"))));
        if from_client {
            let not_handle = ast.ne(ast.invoke(TYPEOF, [ast.name(received)]), ast.string("InstanceHandle"));
            out.push(when(not_handle, vec![self.refuse()]));
        }
        let class = match kind {
            InstanceKind::Instance { class } => class,
            InstanceKind::Handle => {
                out.push(Stmt::Local {
                    name: value,
                    ty: Some("InstanceHandle".into()),
                    value: Some(ast.name(received)),
                });
                return;
            }
        };
        let resolved = ast.method(ast.cast(ast.name(received), "any"), "Get", []);
        let instance = if from_client { resolved } else { ast.if_else(ast.name(received), resolved, ast.nil()) };
        let luau_type = format!("{}?", instance_class(class));
        out.push(Stmt::Local { name: value, ty: Some(luau_type.into()), value: Some(instance) });
        if let (true, Some(class)) = (from_client, class) {
            let is_a = ast.method(ast.name(value), "IsA", [ast.string(class)]);
            out.push(when(ast.binary(BinOp::And, ast.name(value), ast.not(is_a)), vec![self.refuse()]));
        }
    }
}
