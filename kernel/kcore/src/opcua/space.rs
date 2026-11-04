//! The address space: namespace 0's nodes that every server has, and an application's objects and variables
//! under Objects, in a table of fixed size. References are only those a tree has: each node's from its parent,
//! and its type definition.

use super::binary::{Identifier, NodeId, Value};
use super::ids;
use super::status::{self, StatusCode};

/// What kind of node it is. Only objects and variables are here: types, methods and views aren't.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeClass {
    Object = 1,
    Variable = 2,
}

/// How a node's named in its namespace, for the nodes here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Numeric(u32),
    String(&'static str),
}

/// A variable's string, kept in the node.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Text {
    bytes: [u8; Text::MAX],
    len: u8,
}

impl Text {
    pub const MAX: usize = 32;

    /// `None` if it's longer than [`Text::MAX`] bytes.
    pub fn new(text: &str) -> Option<Self> {
        let mut bytes = [0; Self::MAX];
        bytes.get_mut(..text.len())?.copy_from_slice(text.as_bytes());
        Some(Self {
            bytes,
            len: text.len() as u8,
        })
    }

    pub fn as_str(&self) -> &str {
        // Only ever made from a str, whole.
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

/// What a variable holds.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stored {
    Boolean(bool),
    Byte(u8),
    Int32(i32),
    UInt32(u32),
    Int64(i64),
    Float(f32),
    Double(f64),
    DateTime(i64),
    String(Text),
}

impl Stored {
    pub fn value(&self) -> Value<'_> {
        match self {
            Self::Boolean(v) => Value::Boolean(*v),
            Self::Byte(v) => Value::Byte(*v),
            Self::Int32(v) => Value::Int32(*v),
            Self::UInt32(v) => Value::UInt32(*v),
            Self::Int64(v) => Value::Int64(*v),
            Self::Float(v) => Value::Float(*v),
            Self::Double(v) => Value::Double(*v),
            Self::DateTime(v) => Value::DateTime(*v),
            Self::String(v) => Value::String(v.as_str()),
        }
    }

    /// The same type, holding what was written, or why not. A write has to be of the variable's own type,
    /// as Part 4 §5.10.4 says: an Int64 isn't taken for an Int32.
    pub fn with(&self, value: &Value<'_>) -> Result<Self, StatusCode> {
        Ok(match (self, *value) {
            (Self::Boolean(_), Value::Boolean(v)) => Self::Boolean(v),
            (Self::Byte(_), Value::Byte(v)) => Self::Byte(v),
            (Self::Int32(_), Value::Int32(v)) => Self::Int32(v),
            (Self::UInt32(_), Value::UInt32(v)) => Self::UInt32(v),
            (Self::Int64(_), Value::Int64(v)) => Self::Int64(v),
            (Self::Float(_), Value::Float(v)) => Self::Float(v),
            (Self::Double(_), Value::Double(v)) => Self::Double(v),
            (Self::DateTime(_), Value::DateTime(v)) => Self::DateTime(v),
            (Self::String(_), Value::String(v)) => Self::String(Text::new(v).ok_or(status::BAD_OUT_OF_RANGE)?),
            _ => return Err(status::BAD_TYPE_MISMATCH),
        })
    }

    fn data_type(&self) -> u32 {
        u32::from(self.value().type_id())
    }
}

/// What the server works out for itself when it's read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Computed {
    CurrentTime,
    StartTime,
    State,
    NamespaceArray,
    ServerArray,
    ServerStatus,
    ServiceLevel,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Content {
    /// An object.
    None,
    Stored(Stored),
    Computed(Computed),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Node {
    pub ns: u16,
    pub key: Key,
    pub class: NodeClass,
    pub name_ns: u16,
    pub name: &'static str,
    pub parent: Option<usize>,
    /// The reference from the parent to this.
    pub reference: u32,
    pub type_definition: u32,
    pub content: Content,
    pub data_type: u32,
    /// -1 for a scalar, 1 for an array.
    pub value_rank: i32,
    pub writable: bool,
    /// When the value last changed, as a DateTime, and how many writes from clients it's had.
    pub changed_at: i64,
    pub writes: u32,
}

impl Node {
    pub fn node_id(&self) -> NodeId<'static> {
        NodeId {
            ns: self.ns,
            id: match self.key {
                Key::Numeric(id) => Identifier::Numeric(id),
                Key::String(id) => Identifier::String(id),
            },
        }
    }

    fn is(&self, node: &NodeId<'_>) -> bool {
        self.ns == node.ns
            && match (self.key, node.id) {
                (Key::Numeric(a), Identifier::Numeric(b)) => a == b,
                (Key::String(a), Identifier::String(b)) => a == b,
                _ => false,
            }
    }
}

/// A node, as the application has it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Handle(pub usize);

/// Why a node couldn't be added or changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpaceError {
    /// The table is full.
    Full,
    /// There's no such parent, or it isn't an object.
    NoParent,
    /// Its NodeId is taken.
    Duplicate,
    /// Not of the variable's type, or not a variable.
    Mismatch,
    /// Namespace 0 is the standard's.
    ReservedNamespace,
}

pub struct AddressSpace<const N: usize> {
    nodes: [Option<Node>; N],
    len: usize,
    /// Namespace 1's URI: the application's.
    pub namespace_uri: &'static str,
    pub application_uri: &'static str,
}

/// The nodes every server here has, in this order, which their parents' indices rely on.
const STANDARD: usize = 12;

const fn object(id: u32, name: &'static str, parent: Option<usize>, reference: u32, type_definition: u32) -> Node {
    Node {
        ns: 0,
        key: Key::Numeric(id),
        class: NodeClass::Object,
        name_ns: 0,
        name,
        parent,
        reference,
        type_definition,
        content: Content::None,
        data_type: 0,
        value_rank: -1,
        writable: false,
        changed_at: 0,
        writes: 0,
    }
}

/// One of the server's own, under `parent` by `reference`, of `data_type`, worked out when it's read.
const fn property(
    id: u32,
    name: &'static str,
    parent: usize,
    reference: u32,
    computed: Computed,
    data_type: u32,
) -> Node {
    let type_definition = if reference == ids::HAS_PROPERTY {
        ids::PROPERTY_TYPE
    } else if id == ids::SERVER_STATUS {
        ids::SERVER_STATUS_TYPE
    } else {
        ids::BASE_DATA_VARIABLE_TYPE
    };
    let mut node = object(id, name, Some(parent), reference, type_definition);
    node.class = NodeClass::Variable;
    node.content = Content::Computed(computed);
    node.data_type = data_type;
    node.value_rank = if data_type == ids::STRING { 1 } else { -1 };
    node
}

/// A table rather than code, so that making a space puts no more than one node at a time on the stack: LLVM's
/// Xtensa backend can't build a frame the size of twelve of them.
const STANDARD_NODES: [Node; STANDARD] = {
    use ids::*;
    [
        object(ROOT_FOLDER, "Root", None, 0, FOLDER_TYPE),
        object(OBJECTS_FOLDER, "Objects", Some(0), ORGANIZES, FOLDER_TYPE),
        object(TYPES_FOLDER, "Types", Some(0), ORGANIZES, FOLDER_TYPE),
        object(VIEWS_FOLDER, "Views", Some(0), ORGANIZES, FOLDER_TYPE),
        object(SERVER, "Server", Some(1), ORGANIZES, SERVER_TYPE),
        property(
            SERVER_SERVER_ARRAY,
            "ServerArray",
            4,
            HAS_PROPERTY,
            Computed::ServerArray,
            STRING,
        ),
        property(
            SERVER_NAMESPACE_ARRAY,
            "NamespaceArray",
            4,
            HAS_PROPERTY,
            Computed::NamespaceArray,
            STRING,
        ),
        property(
            SERVER_STATUS,
            "ServerStatus",
            4,
            HAS_COMPONENT,
            Computed::ServerStatus,
            SERVER_STATUS_DATA_TYPE,
        ),
        property(
            SERVER_STATUS_START_TIME,
            "StartTime",
            7,
            HAS_COMPONENT,
            Computed::StartTime,
            UTC_TIME,
        ),
        property(
            SERVER_STATUS_CURRENT_TIME,
            "CurrentTime",
            7,
            HAS_COMPONENT,
            Computed::CurrentTime,
            UTC_TIME,
        ),
        property(
            SERVER_STATUS_STATE,
            "State",
            7,
            HAS_COMPONENT,
            Computed::State,
            SERVER_STATE,
        ),
        property(
            SERVER_SERVICE_LEVEL,
            "ServiceLevel",
            4,
            HAS_PROPERTY,
            Computed::ServiceLevel,
            BYTE,
        ),
    ]
};

impl<const N: usize> AddressSpace<N> {
    /// Namespace 0's nodes, and namespace 1 named `namespace_uri`. `N` has to have room for more than them: twelve.
    pub fn new(namespace_uri: &'static str, application_uri: &'static str) -> Self {
        let mut space = Self::empty();
        space.reset(namespace_uri, application_uri);
        space
    }

    /// Nothing at all, not even namespace 0's nodes, for a static to start as: see [`AddressSpace::reset`].
    pub const fn empty() -> Self {
        Self {
            nodes: [None; N],
            len: 0,
            namespace_uri: "",
            application_uri: "",
        }
    }

    /// Only namespace 0's nodes, and namespace 1 named `namespace_uri`, made where it is: a space of more than a
    /// few nodes is kilobytes, which a stack shouldn't have to hold to move it.
    pub fn reset(&mut self, namespace_uri: &'static str, application_uri: &'static str) {
        assert!(N > STANDARD);
        self.nodes.fill(None);
        self.len = 0;
        self.namespace_uri = namespace_uri;
        self.application_uri = application_uri;
        for node in STANDARD_NODES {
            self.push(node);
        }
    }

    fn push(&mut self, node: Node) -> Option<usize> {
        let slot = self.nodes.get_mut(self.len)?;
        *slot = Some(node);
        self.len += 1;
        Some(self.len - 1)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn node(&self, index: usize) -> Option<&Node> {
        self.nodes.get(index)?.as_ref()
    }

    fn node_mut(&mut self, index: usize) -> Option<&mut Node> {
        self.nodes.get_mut(index)?.as_mut()
    }

    pub fn find(&self, id: &NodeId<'_>) -> Option<usize> {
        self.nodes[..self.len]
            .iter()
            .position(|node| node.as_ref().is_some_and(|n| n.is(id)))
    }

    /// The nodes whose parent this is, in the order they were added.
    pub fn children(&self, parent: usize) -> impl Iterator<Item = usize> + '_ {
        (0..self.len).filter(move |&i| self.nodes[i].as_ref().is_some_and(|n| n.parent == Some(parent)))
    }

    fn add(&mut self, parent: &NodeId<'_>, node: Node) -> Result<Handle, SpaceError> {
        if node.ns == 0 {
            return Err(SpaceError::ReservedNamespace);
        }
        let parent = self.find(parent).ok_or(SpaceError::NoParent)?;
        if self.node(parent).is_none_or(|p| p.class != NodeClass::Object) {
            return Err(SpaceError::NoParent);
        }
        if self.find(&node.node_id()).is_some() {
            return Err(SpaceError::Duplicate);
        }
        let index = self.push(Node {
            parent: Some(parent),
            ..node
        });
        index.map(Handle).ok_or(SpaceError::Full)
    }

    /// Adds a folder under an object: Objects is `NodeId::numeric(0, ids::OBJECTS_FOLDER)`.
    pub fn add_folder(
        &mut self,
        parent: &NodeId<'_>,
        ns: u16,
        key: Key,
        name: &'static str,
    ) -> Result<Handle, SpaceError> {
        self.add_object(parent, ns, key, name, ids::FOLDER_TYPE, ids::ORGANIZES)
    }

    /// Adds an object, of a type in namespace 0, by `reference` from its parent.
    pub fn add_object(
        &mut self,
        parent: &NodeId<'_>,
        ns: u16,
        key: Key,
        name: &'static str,
        type_definition: u32,
        reference: u32,
    ) -> Result<Handle, SpaceError> {
        self.add(
            parent,
            Node {
                ns,
                key,
                class: NodeClass::Object,
                name_ns: ns,
                name,
                parent: None,
                reference,
                type_definition,
                content: Content::None,
                data_type: 0,
                value_rank: -1,
                writable: false,
                changed_at: 0,
                writes: 0,
            },
        )
    }

    /// Adds a variable under an object, by HasComponent, holding `value`, which clients may write if `writable`.
    pub fn add_variable(
        &mut self,
        parent: &NodeId<'_>,
        ns: u16,
        key: Key,
        name: &'static str,
        value: Stored,
        writable: bool,
    ) -> Result<Handle, SpaceError> {
        self.add(
            parent,
            Node {
                ns,
                key,
                class: NodeClass::Variable,
                name_ns: ns,
                name,
                parent: None,
                reference: ids::HAS_COMPONENT,
                type_definition: ids::BASE_DATA_VARIABLE_TYPE,
                content: Content::Stored(value),
                data_type: value.data_type(),
                value_rank: -1,
                writable,
                changed_at: 0,
                writes: 0,
            },
        )
    }

    /// What a variable holds, if it's one that holds something.
    pub fn get(&self, handle: Handle) -> Option<Stored> {
        match self.node(handle.0)?.content {
            Content::Stored(stored) => Some(stored),
            _ => None,
        }
    }

    /// How many times clients have written it.
    pub fn writes(&self, handle: Handle) -> u32 {
        self.node(handle.0).map_or(0, |n| n.writes)
    }

    /// Sets what a variable holds, as the application, at the time `now`. It has to be of the same type.
    pub fn set(&mut self, handle: Handle, value: Stored, now: i64) -> Result<(), SpaceError> {
        let node = self.node_mut(handle.0).ok_or(SpaceError::Mismatch)?;
        let Content::Stored(old) = node.content else {
            return Err(SpaceError::Mismatch);
        };
        if core::mem::discriminant(&old) != core::mem::discriminant(&value) {
            return Err(SpaceError::Mismatch);
        }
        if old != value {
            node.changed_at = now;
        }
        node.content = Content::Stored(value);
        Ok(())
    }

    /// A client's write of a value, which the node has to allow and be the type of.
    pub fn write(&mut self, index: usize, value: &Value<'_>, now: i64) -> StatusCode {
        let Some(node) = self.node_mut(index) else {
            return status::BAD_NODE_ID_UNKNOWN;
        };
        let Content::Stored(old) = node.content else {
            return status::BAD_NOT_WRITABLE;
        };
        if !node.writable {
            return status::BAD_NOT_WRITABLE;
        }
        match old.with(value) {
            Ok(new) => {
                if new != old {
                    node.changed_at = now;
                }
                node.content = Content::Stored(new);
                node.writes = node.writes.wrapping_add(1);
                status::GOOD
            }
            Err(code) => code,
        }
    }
}
