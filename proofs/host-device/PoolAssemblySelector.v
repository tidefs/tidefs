(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One entry per --pool-uuid occurrence. None at an occurrence means
   the value was missing or did not decode as sixteen hexadecimal bytes. *)
Inductive scan_route (Uuid : Type) := Refuse | Discover | Select (uuid : Uuid).
Arguments Refuse {Uuid}.
Arguments Discover {Uuid}.
Arguments Select {Uuid} _.

Definition plan {Uuid} (occurrences : list (option Uuid)) : scan_route Uuid :=
  match occurrences with
  | [] => Discover
  | [Some uuid] => Select uuid
  | _ => Refuse
  end.

Theorem unselected_discovery_only_when_omitted {Uuid} (args : list (option Uuid)) :
  plan args = Discover <-> args = [].
Proof. destruct args as [|[uuid|] [|extra more]]; cbn; split; congruence. Qed.

Theorem unique_valid_selector_is_preserved {Uuid} (uuid : Uuid) :
  plan [Some uuid] = Select uuid.
Proof. reflexivity. Qed.

Theorem malformed_or_repeated_selector_refuses {Uuid} (a b : option Uuid) more :
  @plan Uuid [None] = Refuse /\ plan (a :: b :: more) = Refuse.
Proof. destruct a; split; reflexivity. Qed.

Print Assumptions unselected_discovery_only_when_omitted.
Print Assumptions unique_valid_selector_is_preserved.
Print Assumptions malformed_or_repeated_selector_refuses.
