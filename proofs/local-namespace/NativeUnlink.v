(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section LastLink.
  Context {K I Data : Type}.
  Variable same : forall a b : K, {a = b} + {a <> b}.
  Definition names := K -> option I.
  Definition erase (before : names) target : names :=
    fun name => if same name target then None else before name.
  Definition durable (sealed : bool) (before : names) target :=
    if sealed then erase before target else before.
  Definition held (still_open : bool) (bytes : Data) :=
    if still_open then Some bytes else None.
  Theorem unlink_changes_only_target before target :
    durable true before target target = None /\
      (forall k, k <> target -> durable true before target k = before k).
  Proof.
    unfold durable, erase. split.
    - destruct (same target target); congruence.
    - intros k Diff. destruct (same k target); congruence.
  Qed.
  Theorem unsealed_never_removes before target : durable false before target = before.
  Proof. reflexivity. Qed.
  Theorem cold_view_does_not_inherit_pins (data : Data) : held false data = None.
  Proof. reflexivity. Qed.
  Theorem last_link_keeps_pin (before : names) name (data : Data) :
    durable true before name name = None /\ held true data = Some data.
  Proof. split; [apply unlink_changes_only_target|reflexivity]. Qed.
End LastLink.
Print Assumptions unlink_changes_only_target.
Print Assumptions unsealed_never_removes.
Print Assumptions cold_view_does_not_inherit_pins.
Print Assumptions last_link_keeps_pin.
