(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* Model the components printed in a list selector. The ordinary CLI selector
   admits one @ separator; the model does not cover other catalog inputs. *)
Inductive Filesystem (Path : Type) := Root | Named (path : Path).

Definition selector {Path Name : Type} (fs : Filesystem Path) (name : Name)
    : option Path * Name :=
  match fs with
  | Root _ => (None, name)
  | Named _ path => (Some path, name)
  end.

Theorem root_keeps_short_name {Path Name : Type} (name : Name) :
  selector (Root Path) name = (None, name).
Proof. reflexivity. Qed.

Theorem equal_named_selectors_require_the_same_filesystem {Path Name : Type}
    (first second : Path) (name : Name) :
  selector (Named Path first) name = selector (Named Path second) name -> first = second.
Proof. cbn. intros same; now injection same. Qed.

Print Assumptions root_keeps_short_name.
Print Assumptions equal_named_selectors_require_the_same_filesystem.
