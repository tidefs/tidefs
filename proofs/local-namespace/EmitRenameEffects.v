(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import Rename RenameRust RenameEffects.
Local Open Scope string_scope.

Definition render_key k := match k with FromName => "from" | ToName => "to" end.
Definition render_value v := match v with SourceId => "source"
  | TargetId => "target.ok_or(Error::InvalidNamespace)?" end.
Fixpoint render_code c (previous : string) :=
  match c with
  | Return why => match why with
      | Absent => "Err(Error::NameNotFound)" | Occupied => "Err(Error::NameExists)"
      | Unchanged => "Ok(RenameEffect::Keep)"
      | SubmitNone => "Ok(RenameEffect::Publish(None))"
      | SubmitPrevious => "Ok(RenameEffect::Publish(" ++ previous ++ "))" end
  | Erase k next => "names.remove(" ++ render_key k ++ ");
        " ++ render_code next previous
  | SetBinding k v next => "let _old = names.insert(" ++ render_key k ++ ".to_vec(), " ++ render_value v ++ ");
        " ++ render_code next "_old"
  end.
Definition arm a := token a ++ " => {
        " ++ render_code (lower a) "None" ++ "
    },".
Definition render_edits := "match rename_action(mode, source, target) {
    " ++ arm Missing ++ "
    " ++ arm Exists ++ "
    " ++ arm Keep ++ "
    " ++ arm Move ++ "
    " ++ arm Swap ++ "
}".
Set Printing Width 2000.
Redirect "rename-edits" Eval vm_compute in render_edits.
