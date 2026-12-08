(* Only manifest membership is modelled. Records are written before the
   manifest is published; the byte encoding, store I/O, and barrier are trusted. *)
From Stdlib Require Import Lists.List.
Import ListNotations.
Section Manifest.
Variable id : Type.
Definition members_after (prior dirty : list id) (x : id) : Prop :=
  In x prior \/ In x dirty.
Theorem successful_flush_keeps_clean_siblings prior dirty x :
  In x prior -> members_after prior dirty x.
Proof. now left. Qed.
Theorem membership_unchanged_iff_no_new_id prior dirty :
  (forall x, members_after prior dirty x <-> In x prior) <-> incl dirty prior.
Proof.
  split.
  - intros H x Hx. apply (proj1 (H x)); now right.
  - intros H x; split; [intros [Hx | Hx]; auto | now left].
Qed.
End Manifest.
