From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* The Pool observation is opaque. Equality entails the same selected ordinary
   raw payload, receipt and member authority. A missing or hidden pair has no
   identity. Parsing and retention of actual bytes are trusted here. *)
Section Evidence.
  Context {K C I : Type}.
  Variable observe : K -> option I.
  Variable expected : K * C.
  Variable closure : list K.
  Variable checked : (K * C) -> list (K * option I) -> list K -> Prop.
  Variable dependencies : list K.
  Definition witness := map (fun key => (key, observe key)) dependencies.

  Definition reusable (old_entry : K * C) (old_witness : list (K * option I)) :=
    old_entry = expected /\ old_witness = witness /\
    Forall (fun entry => snd entry <> None) old_witness.

  Theorem reusable_entry_has_current_closure old_entry old_witness :
    checked old_entry old_witness closure -> reusable old_entry old_witness ->
    checked expected witness closure.
  Proof. intros H [-> [-> _]]; exact H. Qed.

  Theorem missing_dependency_refuses_reuse old_entry old_witness key :
    In key dependencies -> observe key = None ->
    ~ reusable old_entry old_witness.
  Proof.
    intros Hin Hmissing [_ [-> Hall]].
    rewrite Forall_forall in Hall.
    assert (Hpresent : snd (key, observe key) <> None).
    { apply Hall. unfold witness. apply in_map_iff. exists key; split; [reflexivity | exact Hin]. }
    apply Hpresent. cbn. exact Hmissing.
  Qed.
End Evidence.

(* Cached evidence can remove a strict read, not add or remove a manifest edge.
   Publication still requires all edges from the selected root and held roots. *)
Section Selection.
  Context {K : Type}.
  Variable roots : list (list K).
  Definition protected (keys : list K) :=
    forall root key, In root roots -> In key root -> In key keys.
  Theorem complete_protection_rejects_reachable_deletion keys key root :
    protected keys -> In root roots -> In key root -> In key keys.
  Proof. firstorder. Qed.
End Selection.

Definition usable_append (left reserve : nat) := left - reserve.
Definition low_append (left reserve target : nat) :=
  usable_append left reserve <= target.

Theorem no_data_credit_triggers_checkpoint left reserve target :
  left <= reserve -> low_append left reserve target.
Proof. unfold low_append, usable_append. lia. Qed.

Theorem reserve_adjustment_preserves_original_trigger left reserve target :
  left <= target -> low_append left reserve target.
Proof. unfold low_append, usable_append. lia. Qed.

Theorem reserve_adjustment_triggers_at_usable_target reserve target :
  low_append (reserve + target) reserve target.
Proof. unfold low_append, usable_append. lia. Qed.
