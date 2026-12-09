(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import RawCheckpointWindow RawOnlineWindow.

(* The packing planner reserves descriptor, inventory and copied records
   together in one predecessor-free gap. Records and metadata may be adjacent
   but do not overlap. The new writable window is only named before selection. *)
Definition within inner outer :=
  first outer <= first inner /\ limit inner <= limit outer.
Definition low gap bytes := {| first := first gap; limit := first gap + bytes |}.
Definition high gap bytes := {| first := limit gap - bytes; limit := limit gap |}.

Lemma pack_at_either_end_fits gap bytes :
  first gap + bytes <= limit gap ->
  within (low gap bytes) gap /\ within (high gap bytes) gap.
Proof. unfold within, low, high; simpl; lia. Qed.

Theorem unselected_pack_writes_do_not_touch_predecessor held gap pack x :
  avoids held gap -> within pack gap -> covers pack x ->
  ~ exists old, In old held /\ covers old x.
Proof.
  intros A B W. eapply reserve_preserves_predecessor; [exact A|].
  unfold within in B. unfold covers in *. lia.
Qed.

Theorem successor_appends_exclude_selected_records packed fixed window x :
  avoids (packed :: fixed) window -> covers window x ->
  ~ exists old, In old (packed :: fixed) /\ covers old x.
Proof. apply reserve_preserves_predecessor. Qed.

Theorem idle_repack_increases_credit old new c :
  old < new -> c = Verified -> old < offered c old new.
Proof.
  intros H ->. unfold offered, enough, selectable_credit.
  rewrite (proj2 (Nat.leb_le _ _) (Nat.lt_le_incl _ _ H)). exact H.
Qed.

(* The final budget sample uses the actual staging capacity when it falls
   below the preset cap. Bytes [stage] and [metadata] denote aligned bounds
   computed by the planner. [copied] is the sum of framed source extents. *)
Definition clamped_copy_budget stage metadata preset :=
  Nat.min preset (stage - metadata).

Theorem useful_copy_below_preset_fits_exact_staging_budget
    stage metadata preset copied :
  metadata + copied <= stage -> copied <= preset ->
  copied <= clamped_copy_budget stage metadata preset.
Proof. unfold clamped_copy_budget; lia. Qed.

Theorem clamped_pack_reserves_no_bytes_outside_staging gap metadata preset :
  first gap + metadata <= limit gap ->
  let budget := clamped_copy_budget (limit gap - first gap) metadata preset in
  within (low gap (metadata + budget)) gap /\
  within (high gap (metadata + budget)) gap.
Proof.
  intros Fits; cbn zeta. apply pack_at_either_end_fits.
  unfold clamped_copy_budget; lia.
Qed.

Print Assumptions useful_copy_below_preset_fits_exact_staging_budget.
Print Assumptions clamped_pack_reserves_no_bytes_outside_staging.
