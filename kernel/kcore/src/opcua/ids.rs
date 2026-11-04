//! Namespace 0's numbers that this server uses, from Part 6's NodeIds.csv: services' binary encodings, the
//! standard nodes, reference types, types and attributes.

// Each service's request and response, by their DefaultBinary encodings.
pub const SERVICE_FAULT: u32 = 397;
pub const FIND_SERVERS_REQUEST: u32 = 422;
pub const FIND_SERVERS_RESPONSE: u32 = 425;
pub const GET_ENDPOINTS_REQUEST: u32 = 428;
pub const GET_ENDPOINTS_RESPONSE: u32 = 431;
pub const OPEN_SECURE_CHANNEL_REQUEST: u32 = 446;
pub const OPEN_SECURE_CHANNEL_RESPONSE: u32 = 449;
pub const CLOSE_SECURE_CHANNEL_REQUEST: u32 = 452;
pub const CREATE_SESSION_REQUEST: u32 = 461;
pub const CREATE_SESSION_RESPONSE: u32 = 464;
pub const ACTIVATE_SESSION_REQUEST: u32 = 467;
pub const ACTIVATE_SESSION_RESPONSE: u32 = 470;
pub const CLOSE_SESSION_REQUEST: u32 = 473;
pub const CLOSE_SESSION_RESPONSE: u32 = 476;
pub const BROWSE_REQUEST: u32 = 527;
pub const BROWSE_RESPONSE: u32 = 530;
pub const BROWSE_NEXT_REQUEST: u32 = 533;
pub const BROWSE_NEXT_RESPONSE: u32 = 536;
pub const TRANSLATE_BROWSE_PATHS_REQUEST: u32 = 554;
pub const TRANSLATE_BROWSE_PATHS_RESPONSE: u32 = 557;
pub const READ_REQUEST: u32 = 631;
pub const READ_RESPONSE: u32 = 634;
pub const WRITE_REQUEST: u32 = 673;
pub const WRITE_RESPONSE: u32 = 676;
pub const CREATE_MONITORED_ITEMS_REQUEST: u32 = 751;
pub const CREATE_MONITORED_ITEMS_RESPONSE: u32 = 754;
pub const DELETE_MONITORED_ITEMS_REQUEST: u32 = 781;
pub const DELETE_MONITORED_ITEMS_RESPONSE: u32 = 784;
pub const CREATE_SUBSCRIPTION_REQUEST: u32 = 787;
pub const CREATE_SUBSCRIPTION_RESPONSE: u32 = 790;
pub const MODIFY_SUBSCRIPTION_REQUEST: u32 = 793;
pub const MODIFY_SUBSCRIPTION_RESPONSE: u32 = 796;
pub const SET_PUBLISHING_MODE_REQUEST: u32 = 799;
pub const SET_PUBLISHING_MODE_RESPONSE: u32 = 802;
pub const DATA_CHANGE_NOTIFICATION: u32 = 811;
pub const PUBLISH_REQUEST: u32 = 826;
pub const PUBLISH_RESPONSE: u32 = 829;
pub const REPUBLISH_REQUEST: u32 = 832;
pub const REPUBLISH_RESPONSE: u32 = 835;
pub const DELETE_SUBSCRIPTIONS_REQUEST: u32 = 847;
pub const DELETE_SUBSCRIPTIONS_RESPONSE: u32 = 850;
pub const ANONYMOUS_IDENTITY_TOKEN: u32 = 321;
pub const SERVER_STATUS_DATA_TYPE_ENCODING: u32 = 864;

// Standard nodes.
pub const ROOT_FOLDER: u32 = 84;
pub const OBJECTS_FOLDER: u32 = 85;
pub const TYPES_FOLDER: u32 = 86;
pub const VIEWS_FOLDER: u32 = 87;
pub const SERVER: u32 = 2253;
pub const SERVER_SERVER_ARRAY: u32 = 2254;
pub const SERVER_NAMESPACE_ARRAY: u32 = 2255;
pub const SERVER_STATUS: u32 = 2256;
pub const SERVER_STATUS_START_TIME: u32 = 2257;
pub const SERVER_STATUS_CURRENT_TIME: u32 = 2258;
pub const SERVER_STATUS_STATE: u32 = 2259;
pub const SERVER_SERVICE_LEVEL: u32 = 2267;

// Reference types.
pub const REFERENCES: u32 = 31;
pub const NON_HIERARCHICAL_REFERENCES: u32 = 32;
pub const HIERARCHICAL_REFERENCES: u32 = 33;
pub const HAS_CHILD: u32 = 34;
pub const ORGANIZES: u32 = 35;
pub const HAS_TYPE_DEFINITION: u32 = 40;
pub const AGGREGATES: u32 = 44;
pub const HAS_SUBTYPE: u32 = 45;
pub const HAS_PROPERTY: u32 = 46;
pub const HAS_COMPONENT: u32 = 47;

/// Each reference type this has, and its supertype.
const REFERENCE_SUPERTYPES: [(u32, u32); 9] = [
    (NON_HIERARCHICAL_REFERENCES, REFERENCES),
    (HIERARCHICAL_REFERENCES, REFERENCES),
    (HAS_CHILD, HIERARCHICAL_REFERENCES),
    (ORGANIZES, HIERARCHICAL_REFERENCES),
    (HAS_TYPE_DEFINITION, NON_HIERARCHICAL_REFERENCES),
    (AGGREGATES, HAS_CHILD),
    (HAS_SUBTYPE, HAS_CHILD),
    (HAS_PROPERTY, AGGREGATES),
    (HAS_COMPONENT, AGGREGATES),
];

/// Whether `kind` is `of`, or one of its subtypes when `subtypes` says to look.
pub fn is_reference(kind: u32, of: u32, subtypes: bool) -> bool {
    if kind == of {
        return true;
    }
    if !subtypes {
        return false;
    }
    let mut at = kind;
    while let Some(&(_, parent)) = REFERENCE_SUPERTYPES.iter().find(|(child, _)| *child == at) {
        if parent == of {
            return true;
        }
        at = parent;
    }
    false
}

/// Whether this is a reference type this server knows.
pub fn is_known_reference(kind: u32) -> bool {
    kind == REFERENCES || REFERENCE_SUPERTYPES.iter().any(|(child, _)| *child == kind)
}

// Types: object and variable types for HasTypeDefinition, and data types.
pub const BASE_OBJECT_TYPE: u32 = 58;
pub const FOLDER_TYPE: u32 = 61;
pub const BASE_DATA_VARIABLE_TYPE: u32 = 63;
pub const PROPERTY_TYPE: u32 = 68;
pub const SERVER_TYPE: u32 = 2004;
pub const SERVER_STATUS_TYPE: u32 = 2138;
pub const SERVER_STATE: u32 = 852;
pub const SERVER_STATUS_DATA_TYPE: u32 = 862;
pub const STRING: u32 = 12;
pub const BYTE: u32 = 3;
pub const DATE_TIME: u32 = 13;
pub const UTC_TIME: u32 = 294;

/// Those type definitions' names, for a browse to say what a node's type is called.
pub fn type_name(id: u32) -> &'static str {
    match id {
        BASE_OBJECT_TYPE => "BaseObjectType",
        FOLDER_TYPE => "FolderType",
        BASE_DATA_VARIABLE_TYPE => "BaseDataVariableType",
        PROPERTY_TYPE => "PropertyType",
        SERVER_TYPE => "ServerType",
        SERVER_STATUS_TYPE => "ServerStatusType",
        _ => "",
    }
}

// Attributes (Part 6 §A.1).
pub const ATTRIBUTE_NODE_ID: u32 = 1;
pub const ATTRIBUTE_NODE_CLASS: u32 = 2;
pub const ATTRIBUTE_BROWSE_NAME: u32 = 3;
pub const ATTRIBUTE_DISPLAY_NAME: u32 = 4;
pub const ATTRIBUTE_DESCRIPTION: u32 = 5;
pub const ATTRIBUTE_WRITE_MASK: u32 = 6;
pub const ATTRIBUTE_USER_WRITE_MASK: u32 = 7;
pub const ATTRIBUTE_EVENT_NOTIFIER: u32 = 12;
pub const ATTRIBUTE_VALUE: u32 = 13;
pub const ATTRIBUTE_DATA_TYPE: u32 = 14;
pub const ATTRIBUTE_VALUE_RANK: u32 = 15;
pub const ATTRIBUTE_ARRAY_DIMENSIONS: u32 = 16;
pub const ATTRIBUTE_ACCESS_LEVEL: u32 = 17;
pub const ATTRIBUTE_USER_ACCESS_LEVEL: u32 = 18;
pub const ATTRIBUTE_MINIMUM_SAMPLING_INTERVAL: u32 = 19;
pub const ATTRIBUTE_HISTORIZING: u32 = 20;

pub const SECURITY_POLICY_NONE: &str = "http://opcfoundation.org/UA/SecurityPolicy#None";
pub const TRANSPORT_PROFILE: &str = "http://opcfoundation.org/UA-Profile/Transport/uatcp-uasc-uabinary";
