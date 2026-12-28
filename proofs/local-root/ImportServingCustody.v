(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Inductive claim := Available | Guarded | Hosted | Retired | Uncertain.
Inductive step : claim -> claim -> Prop :=
| reserve : step Available Guarded
| register : step Guarded Hosted
| retire_guarded : step Guarded Retired
| retire_hosted : step Hosted Retired
| lose : step Hosted Uncertain.

Theorem no_second_reservation before :
  step before Available -> False.
Proof. intro H. inversion H. Qed.

Definition may_export c := c = Retired.
Theorem unspent_is_not_exportable : ~ may_export Guarded.
Proof. discriminate. Qed.
Theorem uncertain_is_not_exportable : ~ may_export Uncertain.
Proof. discriminate. Qed.
