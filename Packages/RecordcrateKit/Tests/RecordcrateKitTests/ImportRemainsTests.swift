import Testing
@testable import RecordcrateKit

struct ImportRemainsTests {
    @Test func saysWhatStayed() {
        #expect(ImportRemains.exactly(0).note(.row) == "No rows were imported.")
        #expect(ImportRemains.exactly(0).note(.statement) == "No changes were saved.")
        #expect(ImportRemains.exactly(1).note(.row) == "The first row was imported successfully.")
        #expect(ImportRemains.exactly(200).note(.row) == "The first 200 rows were imported successfully.")
        #expect(ImportRemains.atLeast(0).note(.row) == "Some rows may have been imported. Please check the table before trying again.")
        #expect(ImportRemains.atLeast(2).note(.statement) == "The first 2 statements were executed successfully, and more may have been as well. Please check the database before trying again.")
    }

    @Test func numbersRowsFromTheStartOfTheFile() {
        #expect(ImportRemains.renumber("Row 7: bad", by: 500) == "Row 507: bad")
        #expect(ImportRemains.renumber("Rows 1–3: bad", by: 100) == "Rows 101–103: bad")
        #expect(ImportRemains.renumber("Row 7: bad", by: 0) == "Row 7: bad")
        #expect(ImportRemains.renumber("No row 7", by: 5) == "No row 7")
    }
}
