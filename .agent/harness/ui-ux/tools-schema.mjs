export const TOOLS = [
  {
    name: "inspect_app_palette",
    description:
      "Parse semantic CSS tokens (:root, .dark, @theme) for frontend apps and detect theme drift or overrides.",
    inputSchema: {
      type: "object",
      properties: {
        app: {
          type: "string",
          description: "Optional frontend app directory name (e.g. bizdoc, erp, hrm, crm, helpdesk, interactive, workflow). Omit to inspect all apps.",
        },
      },
    },
  },
  {
    name: "catalog_ui_primitives",
    description:
      "Return Cogain shared UI/table/layout/form primitives, key props, and known live pitfalls from frontend/shared.",
    inputSchema: {
      type: "object",
      properties: {
        category: {
          type: "string",
          enum: ["all", "table", "actions", "layout", "form", "state"],
          description: "Primitive category filter (default: all).",
        },
      },
    },
  },
  {
    name: "calculate_viewport_budget",
    description:
      "Estimate horizontal viewport budget (sidebar, zoom, WorkItemDetailLayout/MasterDetailLayout, columns, ActionStack width) before writing TSX.",
    inputSchema: {
      type: "object",
      properties: {
        layout: {
          type: "string",
          enum: ["list", "detail-with-timeline", "master-detail", "report", "dialog", "sheet"],
        },
        viewportWidth: { type: "number", description: "Viewport width in px (default 1440)." },
        viewportHeight: { type: "number", description: "Viewport height in px (default 900)." },
        zoomPercent: { type: "number", description: "Explicit app zoom % (optional; auto-inferred via use-zoom.tsx)." },
        parentSidebarExpanded: { type: "boolean" },
        childSidebarOpen: { type: "boolean" },
        hasApprovalTree: { type: "boolean" },
        hasSidebarExtra: { type: "boolean" },
        leftRatio: { type: "number" },
        hasSelection: { type: "boolean" },
        hasExpander: { type: "boolean" },
        allowHorizontalTableScroll: { type: "boolean" },
        columns: {
          type: "array",
          items: {
            type: "object",
            properties: {
              id: { type: "string" },
              width: { type: "number" },
              minWidth: { type: "number" },
              hidden: { type: "boolean" },
            },
          },
        },
        rowActions: {
          type: "array",
          items: {
            type: "object",
            properties: {
              key: { type: "string" },
              width: { type: "number" },
              hasCustomElement: { type: "boolean" },
              hidden: { type: "boolean" },
            },
          },
        },
        maxVisibleRowActions: { type: "number" },
      },
      required: ["layout"],
    },
  },
  {
    name: "audit_tsx_ux",
    description:
      "Static single-file TSX AST check for ResizableWrapTable footer=, isFetching loading skeleton trap, inline render components, and hardcoded colors.",
    inputSchema: {
      type: "object",
      properties: {
        paths: {
          type: "array",
          items: { type: "string" },
          description: "TSX file paths (repo-relative or absolute) to audit.",
        },
        maxFindings: { type: "number", description: "Maximum findings returned (default 25)." },
      },
      required: ["paths"],
    },
  },
  {
    name: "validate_ux_blueprint",
    description:
      "Pre-code static gate checking UX blueprint completeness, app semantic palette parity, and horizontal viewport budget.",
    inputSchema: {
      type: "object",
      properties: {
        blueprint: {
          type: "object",
          description: "Blueprint object with user_goal, screen_archetype, app, layout, primary_actions, states, viewport_budget_input.",
        },
      },
      required: ["blueprint"],
    },
  },
];
