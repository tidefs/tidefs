(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* Nominations carry no durable authority. Geometry is a read-only
   query; `checked` is the exact current Pool placement predicate. A
   rejected nomination may be retained by replanning, never omitted
   without the same receipt and hold checks. Selector I/O is trusted. *)
Section Projection.
  Context {K Stamp : Type}.
  Variable kept : K -> Prop.
  Variable checked : Stamp -> K -> Prop.

  Definition permits (now : Stamp) (omitted : list K) :=
    Forall (fun k => ~ kept k /\ checked now k) omitted.

  Inductive install (now : Stamp) : option (Stamp * list K) -> Prop :=
  | install_verified : forall keys, permits now keys -> install now (Some (now, keys)).

  Theorem refused_geometry_cannot_install now : ~ install now None.
  Proof. intro H; inversion H. Qed.

  Theorem install_requires_exact_current_pair now observed keys key :
    install now (Some (observed, keys)) -> In key keys ->
    observed = now /\ ~ kept key /\ checked now key.
  Proof.
    intros H member. inversion H as [witness verified]; subst. split; [reflexivity |].
    now apply Forall_forall with (x := key) in verified.
  Qed.

  Theorem subset_retry_retains_obligations now previously_checked retry :
    permits now previously_checked ->
    (forall key, In key retry -> In key previously_checked) -> permits now retry.
  Proof.
    unfold permits. rewrite !Forall_forall. firstorder.
  Qed.
End Projection.
