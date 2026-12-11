From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.

(* Addresses come from the mounted capture. Selection and verification are
   hypotheses: the model does not parse a selector or prove a media barrier. *)
Definition contains (lo hi start bytes : Z) :=
  lo <= start /\ start + bytes <= hi.
Definition separate (lo hi other_lo other_hi : Z) :=
  hi <= other_lo \/ other_hi <= lo.
Definition protects_predecessor (old_still_selectable : Prop)
    (old_lo old_hi start bytes : Z) :=
  old_still_selectable -> separate old_lo old_hi start (start + bytes).

Theorem no_staging_inside_selectable_inventory old_lo old_hi start bytes :
  0 < bytes -> contains old_lo old_hi start bytes ->
  protects_predecessor True old_lo old_hi start bytes -> False.
Proof.
  unfold contains, protects_predecessor, separate.
  intros Hpos [Hlo Hhi] Hsafe. destruct (Hsafe I); lia.
Qed.

Example captured_detached_body_in_projected_hole_is_not_safe :
  forall start,
    contains 21057536 21311488 start 131340 ->
    ~ protects_predecessor True 21057536 21311488 start 131340.
Proof.
  intros start Hfit Hsafe.
  apply (no_staging_inside_selectable_inventory 21057536 21311488 start 131340); [reflexivity | exact Hfit | exact Hsafe].
Qed.

(* A space target, not a wire-format or recovery claim. The spare aligned
   tail can stage a small update without borrowing the predecessor's stop
   or reserve. A full replacement inventory cannot fit in this spare tail. *)
Example captured_side_stage_is_separate :
  forall bytes,
    0 < bytes <= 69632 ->
    contains 268103680 268173312 268103680 bytes /\
    separate 294912 9035776 268103680 (268103680 + bytes) /\
    separate 21057536 21311488 268103680 (268103680 + bytes).
Proof.
  intros bytes Hbytes. unfold contains, separate.
  split; [split; lia|]. split; left; lia.
Qed.

Example full_inventory_cannot_stage_in_side_tail :
  forall start, ~ contains 268103680 268173312 start 253952.
Proof. unfold contains. intros start [Hlo Hhi]; lia. Qed.

Print Assumptions no_staging_inside_selectable_inventory.
Print Assumptions captured_detached_body_in_projected_hole_is_not_safe.
Print Assumptions captured_side_stage_is_separate.
Print Assumptions full_inventory_cannot_stage_in_side_tail.

(* One prospective repair for the captured cut. Both staging steps keep
   the still-selectable inventory intact. The second requires a verified
   first selection and reader fence; geometry alone grants no overwrite. *)
Definition may_reuse_inventory (first_selected_both readers_fenced : bool) :=
  first_selected_both = true /\ readers_fenced = true.

Theorem no_old_inventory_reuse_without_first_selection_and_fence selected fenced :
  may_reuse_inventory selected fenced -> (selected = false \/ fenced = false) -> False.
Proof. unfold may_reuse_inventory. intros [-> ->] [H | H]; discriminate. Qed.

Example captured_prefix_evacuates_only_after_handoff :
  contains 268103680 268173312 268103680 28672 /\
  contains 268103680 268173312 268132352 28672 /\
  separate 268103680 268132352 268132352 268161024 /\
  contains 21057536 21311488 21057536 (539869 - 294912) /\
  9035776 - 540672 < 8371200 + 96 + 360768 /\
  8371200 + 96 + 360768 <= 9035776 - 294912.
Proof. unfold contains, separate. repeat split; lia. Qed.

Print Assumptions no_old_inventory_reuse_without_first_selection_and_fence.
Print Assumptions captured_prefix_evacuates_only_after_handoff.
