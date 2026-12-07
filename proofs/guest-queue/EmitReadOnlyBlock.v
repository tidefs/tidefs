(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
From TideGuest Require Import ReadOnlyBlock.
Open Scope string_scope.
Definition expr a := match a with
| InOp=>"kind == 0" | OutOp=>"kind == 1" | FlushOp=>"kind == 4" | IdOp=>"kind == 8"
| EmptyInput=>"input == 0" | Positive=>"output > 0" | Bounded=>"output <= 131072"
| Aligned=>"output % 512 == 0" | Fits=>"at + u128::from(output) <= u128::from(capacity)"
| Enabled=>"flush" | SectorZero=>"sector == 0" | EmptyOutput=>"output == 0" | IdSize=>"output == 20" end.
Definition result_expr c := match c with
| ReadData=>"Action::Read(at as u64, output as u32)" | Identity=>"Action::Id"
| FlushOK=>"Action::Empty" | IoError=>"Action::IoError" | Unsupported=>"Action::Unsupported" end.
Fixpoint emit r := match r with Yield c=>result_expr c | Test a yes no=>
 "if " ++ expr a ++ " { " ++ emit yes ++ " } else " ++
 match no with Yield _=>"{ "++emit no++" }" | Test _ _ _=>emit no end end.
Definition body:="{ let at = u128::from(sector) * 512; " ++ emit policy ++ " }".
Set Printing Width 10000.
Redirect "readonly-plan" Eval vm_compute in body.
