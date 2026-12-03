/** Local OS update / restart readiness streamed by the privileged server
 * (ADR-0009). Defaults to "nothing outstanding". */
export interface OsChecks {
  updates_outstanding: boolean;
  restart_outstanding: boolean;
}