(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditLayout.
Local Open Scope string_scope.
Definition pred (n:string) := n ++ ".saturating_sub(1)".
Definition divide (x y:string) := x ++ " / " ++ y.
Definition succ (n:string) := n ++ " + 1".
Definition sub (x y:string) := "(" ++ x ++ " - " ++ y ++ ")".
Definition meet (x y:string) := x ++ ".min(" ++ y ++ ")".
Definition both (x y:string) := x ++ " && " ++ y.
Definition either (x y:string) := "(" ++ x ++ " || " ++ y ++ ")".
Definition render_count := count_with pred divide succ "edit.len" "MAX_PAYLOAD".
(* planner_bounds ensures the subtraction cannot underflow. *)
Definition render_width := width_with sub meet "self.len" "base" "MAX_PAYLOAD".
Definition render_map := indirect_with both either "edit.len != 0" "count > 1"
  "matches!(without_write(0), Some(Chunk::Hole(_)))".
Set Printing Width 2000.
Redirect "edit-count" Eval vm_compute in render_count.
Redirect "edit-width" Eval vm_compute in render_width.
Redirect "edit-map" Eval vm_compute in render_map.
