From Stdlib Require Import Bool.

(* The selected filesystem reference includes its digest and key. The
   opaque Pool witness identifies the payload and receipt births in the
   same imported raw singleton. Off-path media faults aren't observations.
   Reusing both identifies prior verified bytes; before any durable effect,
   the mounted path must check the selected root again. *)
Section Anchor.
  Context {Root Receipt Anchor : Type}.
  Variable authenticated : Root -> Receipt -> Anchor -> Prop.

  Definition witness_matches (root : Root) (receipt : Receipt)
      (current : Root) (observed : option Receipt) :=
    root = current /\ observed = Some receipt.

  Inductive Verification root observed : Anchor -> bool -> Prop :=
  | strict anchor receipt : observed = Some receipt ->
      authenticated root receipt anchor -> Verification root observed anchor true
  | retained anchor cached_root receipt :
      witness_matches cached_root receipt root observed ->
      authenticated cached_root receipt anchor -> Verification root observed anchor false.

  Theorem retained_anchor_is_exact root observed anchor fresh :
    Verification root observed anchor fresh ->
    exists receipt, observed = Some receipt /\ authenticated root receipt anchor.
  Proof.
    intros H. destruct H as [a receipt Heq Hauth | a r receipt [-> Heq] Hauth]; eauto.
  Qed.

  Definition may_reuse log_device batch_flush pressure_fallback :=
    negb (log_device || batch_flush || pressure_fallback).

  Theorem all_io_requires_fresh_read log_device batch_flush pressure_fallback :
    log_device = true \/ batch_flush = true \/ pressure_fallback = true ->
    may_reuse log_device batch_flush pressure_fallback = false.
  Proof. destruct log_device, batch_flush, pressure_fallback; intuition discriminate. Qed.

  Theorem may_reuse_requires_all_memory log_device batch_flush pressure_fallback :
    may_reuse log_device batch_flush pressure_fallback = true ->
    log_device = false /\ batch_flush = false /\ pressure_fallback = false.
  Proof. destruct log_device, batch_flush, pressure_fallback; intuition discriminate. Qed.

  Theorem no_live_witness_blocks_retained root receipt current :
    ~ witness_matches root receipt current None.
  Proof. intros [_ H]. discriminate. Qed.
End Anchor.
Print Assumptions retained_anchor_is_exact.
Print Assumptions all_io_requires_fresh_read.

(* A staged head may survive even when its final sync returns an error.
   Only a fresh owner can resolve that outcome. *)
Inductive head_owner := Ready | ReopenRequired.

Definition finish_head_barrier owner (synced : bool) :=
  match owner with
  | Ready => if synced then Ready else ReopenRequired
  | ReopenRequired => ReopenRequired
  end.

Definition may_change_head owner :=
  match owner with Ready => true | ReopenRequired => false end.

Theorem failed_head_barrier_refuses_further_head_changes :
  may_change_head (finish_head_barrier Ready false) = false.
Proof. reflexivity. Qed.

Theorem another_barrier_does_not_unfence_head synced :
  finish_head_barrier ReopenRequired synced = ReopenRequired.
Proof. reflexivity. Qed.

Print Assumptions failed_head_barrier_refuses_further_head_changes.
Print Assumptions another_barrier_does_not_unfence_head.

(* Mounted namespace and attribute offers now share the same gate. A
   witness needs a raw singleton. That layout requires the checkpoint
   route before journal admission, even for an in-memory append. *)
Module MetadataOffer.
Inductive route := Checkpoint | Append | Refuse.
Definition choose (singleton verified : bool) :=
  if singleton then Checkpoint else if verified then Append else Refuse.
Theorem no_cached_append singleton verified witness :
  (witness = true -> singleton = true) ->
  choose singleton verified = Append -> witness = false /\ verified = true.
Proof. destruct singleton, verified, witness; simpl; intuition discriminate. Qed.
Theorem singleton_requires_checkpoint verified :
  choose true verified = Checkpoint.
Proof. reflexivity. Qed.
Theorem damaged_base_is_never_an_append singleton :
  choose singleton false <> Append.
Proof. destruct singleton; discriminate. Qed.
End MetadataOffer.
Print Assumptions MetadataOffer.no_cached_append.
Print Assumptions MetadataOffer.singleton_requires_checkpoint.
Print Assumptions MetadataOffer.damaged_base_is_never_an_append.
