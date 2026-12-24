//! Interpreter behaviour tests.

mod chords;
mod drums;
mod dynamics;
mod mapped;
mod ornaments;
mod phrases;
mod profiles;
mod sections;
mod swing;

mod native_setup;

#[test]
fn interpreter_refuses_malformed_and_unsupported_project_headers() {
    let mut project = oc_dsl::parse("@project\n").unwrap();
    for version in ["", "invalid", "999.0.0"] {
        project.ocp_version = Some(version.into());
        let error = super::try_interpret(&project, &Default::default()).unwrap_err();
        assert!(error.contains("@ocp"), "{error}");
    }
}
