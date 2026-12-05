(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import SparseRead.
Local Open Scope string_scope.
Definition sub (x y : string) := x ++ ".saturating_sub(" ++ y ++ ")".
Definition meet (x y : string) := x ++ ".min(" ++ y ++ ")".
Definition render_step := let '(take,next,leftover) := step_with sub meet "off" "count" "width" in
  "(" ++ take ++ ", " ++ next ++ ", " ++ leftover ++ ")".
Definition effect a := match a with Skip => "()" | Zeros => "out.resize(out.len() + take, 0)"
  | Verify => "{
            let data = reader.read_frame(&p)?;
            out.extend_from_slice(&data[off..off + take]);
        }" end.
Definition render_piece := "match (take == 0, *chunk) {
        (true, Chunk::Hole(_)) => " ++ effect (dispatch true true) ++ ",
        (true, Chunk::Data(_)) => " ++ effect (dispatch true false) ++ ",
        (false, Chunk::Hole(_)) => " ++ effect (dispatch false true) ++ ",
        (false, Chunk::Data(p)) => " ++ effect (dispatch false false) ++ ",
    }".
Set Printing Width 2000.
Redirect "read-step" Eval vm_compute in render_step.
Redirect "read-piece" Eval vm_compute in render_piece.
